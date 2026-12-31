// SPDX-License-Identifier: GPL-3.0-or-later
// Talk directly to AT-SPI. No global toolkit switch, screen reader or Python bindings.
#include "mpris.h"
#include "pipewire_audio.h"
#include "playlists.h"
#include <algorithm>
#include <atomic>
#include <chrono>
#include <charconv>
#include <dbus/dbus.h>
#include <deque>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string_view>
#include <thread>
#include <unordered_set>

namespace {
using namespace std::chrono_literals;
using Clock = std::chrono::steady_clock;
using Message = std::unique_ptr<DBusMessage, decltype(&dbus_message_unref)>;
constexpr auto accessible = "org.a11y.atspi.Accessible";
constexpr auto action = "org.a11y.atspi.Action";
constexpr auto hyperlink = "org.a11y.atspi.Hyperlink";
constexpr auto root = "/org/a11y/atspi/accessible/root";
constexpr auto player = "/org/mpris/MediaPlayer2";
struct Node {
    std::string bus, path;
};

struct Cursor {
    DBusMessageIter it{};
    explicit Cursor(const Message &reply) { dbus_message_iter_init(reply.get(), &it); }
    Cursor() = default;
    bool more() { return dbus_message_iter_get_arg_type(&it) != DBUS_TYPE_INVALID; }
    void expect(int type) {
        if (dbus_message_iter_get_arg_type(&it) != type)
            throw std::runtime_error("Unexpected D-Bus type");
    }
    Cursor enter(int type) {
        expect(type);
        Cursor child;
        dbus_message_iter_recurse(&it, &child.it);
        dbus_message_iter_next(&it);
        return child;
    }
    template <class T> T get(int type) {
        expect(type);
        T v{};
        dbus_message_iter_get_basic(&it, &v);
        dbus_message_iter_next(&it);
        return v;
    }
    std::string str(int type = DBUS_TYPE_STRING) { return get<const char *>(type); }
    uint32_t number() { return get<uint32_t>(DBUS_TYPE_UINT32); }
};

std::atomic<bool> libraryClosed{};
struct PageChanged : std::runtime_error {
    PageChanged() : std::runtime_error("Deezer changed the accessibility page") {}
};
struct Bus {
    bool library{};
    DBusConnection *session;
    DBusConnection *spi{};
    Clock::time_point deadline;
    explicit Bus(DBusConnection *session, std::chrono::milliseconds timeout = 3500ms)
        : session(session), deadline(Clock::now() + timeout) {}
    ~Bus() {
        if (spi) {
            dbus_connection_close(spi);
            dbus_connection_unref(spi);
        }
    }
    Bus(const Bus &) = delete;
    Bus &operator=(const Bus &) = delete;

    template <class... Args>
    Message call(DBusConnection *bus, const Node &n, const char *iface, const char *method, Args... args) {
        if ((library && libraryClosed.load()) || Clock::now() >= deadline || !bus ||
            !dbus_validate_bus_name(n.bus.c_str(), nullptr) || !dbus_validate_path(n.path.c_str(), nullptr))
            throw std::runtime_error("Desktop unavailable");
        Message msg(dbus_message_new_method_call(n.bus.c_str(), n.path.c_str(), iface, method),
                    dbus_message_unref);
        if (!msg || !dbus_message_append_args(msg.get(), args..., DBUS_TYPE_INVALID))
            throw std::bad_alloc();
        DBusError error = DBUS_ERROR_INIT;
        Message reply(dbus_connection_send_with_reply_and_block(bus, msg.get(), 400, &error),
                      dbus_message_unref);
        const bool stale = dbus_error_has_name(&error, DBUS_ERROR_UNKNOWN_OBJECT);
        dbus_error_free(&error);
        if (stale)
            throw PageChanged();
        if (!reply || dbus_message_get_type(reply.get()) != DBUS_MESSAGE_TYPE_METHOD_RETURN)
            throw std::runtime_error("Desktop request failed");
        return reply;
    }
    void connect() {
        // Activate only the session bus service. Never set org.a11y.Status.IsEnabled.
        auto reply = call(session, {"org.a11y.Bus", "/org/a11y/bus"}, "org.a11y.Bus", "GetAddress");
        auto address = Cursor(reply).str();
        if (!address.starts_with("unix:"))
            throw std::runtime_error("No local AT-SPI bus");
        spi = dbus_connection_open_private(address.c_str(), nullptr);
        if (!spi)
            throw std::runtime_error("AT-SPI unavailable");
        dbus_connection_set_exit_on_disconnect(spi, false);
        if (!dbus_bus_register(spi, nullptr))
            throw std::runtime_error("AT-SPI registration failed");
    }
    Message property(DBusConnection *bus, const Node &n, const char *iface, const char *key) {
        return call(bus, n, DBUS_INTERFACE_PROPERTIES, "Get", DBUS_TYPE_STRING, &iface, DBUS_TYPE_STRING,
                    &key);
    }
    std::string name(const Node &n) {
        auto r = property(spi, n, accessible, "Name");
        return Cursor(r).enter(DBUS_TYPE_VARIANT).str();
    }
    void children(const Node &n, std::deque<Node> &queue, bool registry = false, bool all = false) {
        auto reply = call(spi, n, accessible, "GetChildren");
        auto rows = Cursor(reply).enter(DBUS_TYPE_ARRAY);
        for (size_t i = 0; rows.more(); ++i) {
            if (!all && (i >= 96 || queue.size() >= 512)) {
                if (registry)
                    throw std::runtime_error("Incomplete registry");
                break;
            }

            auto row = rows.enter(DBUS_TYPE_STRUCT);
            Node child{row.str(), row.str(DBUS_TYPE_OBJECT_PATH)};
            if ((registry && child.bus.starts_with(':')) || child.bus == n.bus)
                queue.push_back(child);
        }
    }
    std::optional<Node> application(uint32_t pid) {
        std::deque<Node> apps;
        children({"org.a11y.atspi.Registry", root}, apps, true);
        for (const auto &app : apps) {
            auto dest = app.bus.c_str();
            auto r = call(spi, {DBUS_SERVICE_DBUS, DBUS_PATH_DBUS}, DBUS_INTERFACE_DBUS,
                          "GetConnectionUnixProcessID", DBUS_TYPE_STRING, &dest);
            // The same Flatpak bus proxy owns the MPRIS and AT-SPI connections.
            if (Cursor(r).number() == pid && name(app) == "deezer-desktop")
                return app;
        }
        return {};
    }
    std::optional<Node> locate(const Node &app, std::string_view id) {
        std::deque<Node> q{app};
        for (int i = 0; !q.empty() && i < 256; ++i) {
            auto n = q.front();
            q.pop_front();
            if (attribute(n, "id") == id)
                return n;
            children(n, q);
        }
        return {};
    }
    Node element(const Node &app, std::string_view id) {
        if (auto node = locate(app, id))
            return *node;
        throw std::runtime_error("Deezer page element unavailable");
    }
    std::string uri(const Node &n) {
        int32_t index = 0;
        auto r = call(spi, n, hyperlink, "GetURI", DBUS_TYPE_INT32, &index);
        return Cursor(r).str();
    }
    std::string role(const Node &n) {
        auto r = call(spi, n, accessible, "GetRoleName");
        return Cursor(r).str();
    }
    std::string attribute(const Node &n, std::string_view key) {
        auto r = call(spi, n, accessible, "GetAttributes");
        auto rows = Cursor(r).enter(DBUS_TYPE_ARRAY);
        while (rows.more()) {
            auto row = rows.enter(DBUS_TYPE_DICT_ENTRY);
            auto k = row.str();
            auto v = row.str();
            if (k == key)
                return v;
        }
        return {};
    }
    std::deque<Node> list(const Node &n) {
        std::deque<Node> result;
        children(n, result, false, true);
        return result;
    }
    bool activate(const Node &n, int32_t index) {
        auto result = call(spi, n, action, "DoAction", DBUS_TYPE_INT32, &index);
        return Cursor(result).get<dbus_bool_t>(DBUS_TYPE_BOOLEAN);
    }
    // Chromium exposes an anchor as a "jump" action. Never click its cover,
    // a context menu, or a button based on coordinates.
    void follow(const Node &link, const std::string &address) {
        int32_t i = 0;
        auto r = call(spi, link, action, "GetName", DBUS_TYPE_INT32, &i);
        if (Cursor(r).str() != "jump" || uri(link) != address || !activate(link, i))
            throw std::runtime_error("Deezer link unavailable");
    }
    // Electron can detach the whole page between the link action and the first
    // populated grid. Resolve from the application on each observation. Only
    // observations are retried, never a click whose result might be delayed.
    struct Grid {
        std::deque<Node> rows;
        size_t total;
    };
    std::optional<Grid> currentGrid(const Node &app) {
        auto content = locate(app, "page_content");
        if (!content)
            return {};
        auto sections = list(*content);
        if (sections.size() < 2)
            return {};
        auto header = list(sections.front());
        if (header.size() < 2)
            return {};
        auto count = name(header[1]);
        size_t total{};
        if (std::from_chars(count.data(), count.data() + count.size(), total).ec != std::errc{})
            return {};
        auto rows = list(sections[1]);
        if (rows.empty())
            return {};
        auto fields = list(rows.front());
        if (fields.size() < 2 || role(fields[1]) != "heading")
            return {};
        auto links = list(fields[1]);
        if (links.empty() || role(links.front()) != "link")
            return {};
        auto href = uri(links.front());
        if (!href.ends_with("/library/playlists/history") && playlistId(href).empty())
            return {};
        return Grid{std::move(rows), total};
    }
    bool openLibrary(const Node &app) {
        std::deque<Node> q{app};
        while (!q.empty()) {
            auto n = q.front();
            q.pop_front();
            if (role(n) == "link") {
                auto address = uri(n);
                if (address.starts_with("https://www.deezer.com/") &&
                    address.ends_with("/library/playlists")) {
                    follow(n, address);
                    return true;
                }
            }
            children(n, q);
        }
        return false;
    }
    std::deque<Node> libraryPage(const Node &app) {
        bool followed = false;
        // The renderer first exposes the last card, then arms the next-page
        // observer below it. Track the actual boundary, not the number of cards.
        Node boundary;
        bool exposed = false;
        while (Clock::now() < deadline && !libraryClosed.load()) {
            try {
                if (auto grid = currentGrid(app)) {
                    if (grid->rows.size() >= grid->total)
                        return std::move(grid->rows);
                    const auto &last = grid->rows.back();
                    const bool changed = boundary.path != last.path || boundary.bus != last.bus;
                    if (changed || !exposed) {
                        // Bring the card into view first, then expose the region
                        // beneath it on the next layout. Jumping straight to the
                        // end during navigation can leave pagination untriggered.
                        constexpr uint32_t bottomEdge = 3, topEdge = 2;
                        uint32_t edge = changed ? bottomEdge : topEdge;
                        auto reply =
                            call(spi, last, "org.a11y.atspi.Component", "ScrollTo", DBUS_TYPE_UINT32, &edge);
                        if (!Cursor(reply).get<dbus_bool_t>(DBUS_TYPE_BOOLEAN))
                            throw std::runtime_error("Deezer cannot scroll the playlist grid");
                        boundary = last;
                        exposed = !changed;
                    }
                    followed = true;
                }
            } catch (const PageChanged &) {
                // The old subtree was removed during this read.
            }
            if (!followed)
                followed = openLibrary(app);
            std::this_thread::sleep_for(80ms);
        }
        throw std::runtime_error("Deezer playlist library unavailable");
    }
    static std::string playlistId(std::string_view address) {
        if (!address.starts_with("https://www.deezer.com/"))
            return {};
        auto pos = address.find("/playlist/");
        if (pos == address.npos)
            return {};
        auto id = address.substr(pos + 10);
        if (id.empty() || id.find_first_not_of("0123456789") != id.npos)
            return {};
        return std::string(id);
    }
    struct Card {
        radio::Playlist entry;
        Node link;
        std::string href;
    };
    std::vector<Card> cards(const Node &app, const std::string &target) {
        // A lazy-load can also reorder existing cards. Read one complete
        // snapshot only after the final page is attached.
        auto rows = libraryPage(app);
        std::vector<Card> result;
        std::unordered_set<std::string> ids;
        for (auto &row : rows) {
            auto fields = list(row);
            if (fields.size() < 2 || role(fields[1]) != "heading")
                continue;
            auto links = list(fields[1]);
            if (links.empty() || role(links[0]) != "link")
                continue;
            auto href = uri(links[0]);
            auto id = playlistId(href);
            if (id.empty() || (!target.empty() && id != target) || !ids.insert(id).second)
                continue;
            Card card{{id, name(links[0]), {}}, links[0], href};
            if (!target.empty())
                return {card};
            auto panels = list(fields[0]);
            if (!panels.empty()) {
                auto images = list(panels[0]);
                if (!images.empty())
                    card.entry.art = attribute(images[0], "src");
            }
            result.push_back(std::move(card));
        }
        return result;
    }
    std::deque<Node> playlistHeader(const Node &app) {
        auto page = locate(app, "page_content");
        if (!page)
            return {};
        auto layout = list(*page);
        if (layout.empty())
            return {};
        // Ordinary playlists wrap the header and track list. Favourite tracks
        // places those sections directly under page_content.
        auto id = attribute(layout.front(), "id");
        if (id == "page_naboo_playlist")
            layout = list(layout.front());
        else if (!id.empty())
            return {};
        if (layout.empty() || role(layout.front()) != "section")
            return {};
        return list(layout.front());
    }
    std::optional<Node> listen(const Node &app, const Card &card) {
        follow(card.link, card.href);
        while (Clock::now() < deadline && !libraryClosed.load()) {
            std::this_thread::sleep_for(80ms);
            try {
                auto header = playlistHeader(app);
                bool match = false;
                for (const auto &n : header) {
                    if (role(n) == "heading")
                        match = name(n) == card.entry.name;
                    if (!match || attribute(n, "class").find("chakra-button__group") == std::string::npos)
                        continue;
                    auto actions = list(n);
                    if (actions.empty())
                        continue;
                    auto first = list(actions.front());
                    if (first.size() != 1 || role(first.front()) != "button")
                        continue;
                    auto label = name(first.front());
                    // The active playlist replaces Listen with a status button.
                    // Its action is not a request to start a new playlist.
                    if (label == "Now playing")
                        return {};
                    if (label.empty())
                        continue;
                    if (card.href.find("/en/playlist/") != std::string::npos && label != "Listen" &&
                        label != "Resume")
                        throw std::runtime_error("Unexpected playlist action");
                    return first.front();
                }
            } catch (const PageChanged &) {
                // Only repeat the observation when Electron replaces the page.
            }
        }
        throw std::runtime_error("Cannot confirm Deezer playlist");
    }
    int pressIndex(const Node &n) {
        auto state = call(spi, n, accessible, "GetState");
        if (!(Cursor(state).enter(DBUS_TYPE_ARRAY).number() & (1u << 8)))
            return -1; // ENABLED
        auto actions = call(spi, n, action, "GetActions");
        auto rows = Cursor(actions).enter(DBUS_TYPE_ARRAY);
        int press = -1;
        for (int32_t i = 0; rows.more(); ++i) {
            if (i >= 16)
                return -1;
            rows.enter(DBUS_TYPE_STRUCT);
            // Electron returns empty names in GetActions, but answers GetName.
            auto r = call(spi, n, action, "GetName", DBUS_TYPE_INT32, &i);
            auto text = Cursor(r).str();
            if (text == "click" || text == "press") {
                if (press != -1)
                    return -1;
                press = i;
            }
        }
        return press;
    }
};
std::string fold(std::string s) {
    auto begin = s.find_first_not_of(" \t\r\n");
    if (begin == s.npos)
        return {};
    s = s.substr(begin, s.find_last_not_of(" \t\r\n") - begin + 1);
    for (char &c : s)
        if (c >= 'A' && c <= 'Z')
            c += 'a' - 'A';
    return s;
}
int saved(const std::string &label) {
    // Deezer player actions keyed by “Ajouter aux Coups de cœur” and
    // “Retirer des Coups de cœur”. Several locales use the same English
    // fallback. Compare both complete labels after the same ASCII fold as
    // the AT-SPI name. No locale guessing or substring matches.
    static constexpr struct {
        std::string_view add, remove;
    } actions[] = {
        {"adaugă la piese preferate", "Şterge din piese preferate"},
        {"add to favorite tracks", "remove from favorite tracks"},
        {"add to favourite tracks", "remove from favourite tracks"},
        {"adicionar aos temas favoritos", "remover dos temas favoritos"},
        {"adicionar às mais queridas", "remover das mais queridas"},
        {"aggiungi ai brani preferiti", "rimuovi dai brani preferiti"},
        {"agregar a canciones favoritas", "eliminar de canciones favoritas"},
        {"ajouter aux coups de cœur", "retirer des coups de cœur"},
        {"añadir a canciones favoritas", "eliminar de canciones favoritas"},
        {"dodaj do ♡", "usuń z ulubionych utworów"},
        {"dodaj med priljubljene skladbe", "odstrani iz priljubljenih skladb"},
        {"dodaj u omiljene numere", "ukloni iz omiljenih numera"},
        {"dodaj u omiljene pjesme", "ukloni iz omiljenih pjesama"},
        {"hozzáadás a kedvenc dalokhoz", "törlés a kedvenc dalokból"},
        {"lisää suosikkikappaleisiin", "poista suosikkikappaleista"},
        {"lägg till i Älsklingslåtar", "ta bort från Älsklingslåtar"},
        {"pridať medzi obľúbené skladby", "odstrániť z obľúbených skladieb"},
        {"přidat do oblíbených skladeb", "odebrat z oblíbených skladeb"},
        {"sevdiğim şarkılara ekle", "sevdiğim şarkılardan çıkar"},
        {"tilføj til favoritnumre", "fjern fra favoritnumre"},
        {"voeg toe aan je favoriete nummers", "verwijderen uit je favoriete nummers"},
        {"zu lieblingssongs hinzufügen", "aus lieblingssongs entfernen"},
        {"Добавить в любимые треки", "Удалить из любимых треков"},
        {"Добавяне към любими записи", "Премахване от любими записи"},
        {"Додати до розділу «Улюблені треки»", "Вилучити з улюблених треків"},
        {"إضافة إلى \"الأغاني المفضلة\"", "إزالة من \"الأغاني المفضلة\""},
        {"お気に入りに追加", "お気に入りから削除"},
        // Earlier desktop player versions.
        {"add to favorites", "remove from favorites"},
        {"add to favourites", "remove from favourites"},
        {"add to my favorites", "remove from my favorites"},
        {"add to my favourites", "remove from my favourites"},
        {"ajouter aux favoris", "retirer des favoris"},
        {"ajouter à mes favoris", "retirer de mes favoris"},
    };
    for (const auto &action : actions) {
        if (label == action.add)
            return 0;
        if (label == action.remove)
            return 1;
    }
    if (label == "supprimer des favoris")
        return 1;
    return -1;
}
struct Button {
    Node node;
    int state;
};
Button find(Bus &bus, const Node &bar, const radio::Track &track) {
    const auto title = fold(track.title), artist = fold(track.artist);
    std::deque<Node> q{bar};
    std::optional<Button> button;
    bool song = false, performer = false;
    for (int i = 0; !q.empty() && i < 160; ++i) {
        auto n = q.front();
        q.pop_front();
        auto label = fold(bus.name(n));
        if (!label.empty()) {
            song |= label == title;
            performer |= label == artist || std::any_of(track.artists.begin(), track.artists.end(),
                                                        [&](const auto &a) { return label == fold(a); });
            if (int state = saved(label); state >= 0) {
                auto r = bus.call(bus.spi, n, accessible, "GetRole");
                auto role = Cursor(r).number();
                if (role == 43 || role == 62) { // PUSH_BUTTON, TOGGLE_BUTTON
                    if (button)
                        throw std::runtime_error("Ambiguous favourite");
                    button = Button{n, state};
                }
            }
        }
        bus.children(n, q);
    }
    if (!q.empty() || !button || !song || !performer)
        throw std::runtime_error("Player changed");
    return *button;
}
} // namespace
extern "C" void deezer_library_shutdown() noexcept { libraryClosed.store(true); }
namespace radio {
struct LibrarySession {
    Mpris media;
    Bus bus{media.connection(), 12s};
    std::string owner = media.deezerOwner();
    Node app;
    LibrarySession() {
        bus.library = true;
        if (owner.empty())
            throw std::runtime_error("Deezer offline");
        auto pid = media.pid(owner);
        if (!deezerFlatpak(pid))
            throw std::runtime_error("Unexpected player");
        bus.connect();
        // The player can publish MPRIS before Chromium registers its AT-SPI tree.
        // Stay with that same validated owner through the initial registration.
        while (Clock::now() < bus.deadline && !libraryClosed.load()) {
            if (auto window = bus.application(pid)) {
                app = std::move(*window);
                return;
            }
            if (media.deezerOwner() != owner)
                throw std::runtime_error("Deezer changed during startup");
            std::this_thread::sleep_for(80ms);
        }
        throw std::runtime_error("Deezer accessibility tree unavailable");
    }
};
std::vector<Playlist> playlists() {
    LibrarySession client;
    std::vector<Playlist> result;
    for (auto &card : client.bus.cards(client.app, {}))
        result.push_back(std::move(card.entry));
    return result;
}
bool playPlaylist(const std::string &id, bool activate) {
    if (id.empty())
        return false;
    LibrarySession client;
    auto &bus = client.bus;
    auto entries = bus.cards(client.app, id);
    if (entries.size() != 1)
        return false;
    auto button = bus.listen(client.app, entries.front());
    if (!button)
        return client.media.deezerOwner() == client.owner && client.media.read(client.owner).status == "Playing";
    int index = bus.pressIndex(*button);
    if (index < 0 || client.media.deezerOwner() != client.owner)
        return false;
    return !activate || bus.activate(*button, index);
}
} // namespace radio
// Return the verified saved state, -1 if unavailable, -2 for a changed track.
extern "C" int32_t deezer_favourite(const char *owner, const char *id, int32_t toggle) noexcept {
    try {
        radio::Mpris media;
        if (media.deezerOwner() != owner)
            return -2;
        auto pid = media.pid(owner);
        if (!radio::deezerFlatpak(pid))
            return -1;
        auto track = media.read(owner);
        if (track.id != id)
            return -2;
        Bus bus(media.connection());
        bus.connect();
        auto app = bus.application(pid);
        if (!app)
            return -1;
        auto bar = bus.element(*app,"page_player");
        auto b = find(bus, bar, track);
        int32_t press = bus.pressIndex(b.node);
        auto current = [&] { return media.deezerOwner() == owner && media.read(owner).id == id; };
        if (press < 0 || !current() || saved(fold(bus.name(b.node))) != b.state)
            return -2;
        if (!toggle)
            return b.state;
        if (!bus.activate(b.node,press))
            return -1;
        // An uncertain click must never be repeated. Only re-read the player.
        for (int i = 0; i < 6; ++i) {
            std::this_thread::sleep_for(150ms);
            if (!current())
                return -2;
            auto after = find(bus, bar, track);
            if (after.state != b.state && current())
                return after.state;
        }
    } catch (...) {
        return -1;
    }
    return -1;
}

// Called once on the startup thread. A missing button, empty queue or slow
// renderer is not evidence that accessibility is disabled. Only restart on
// repeated absence of this specific app from a working AT-SPI registry.
extern "C" int32_t deezer_prepare(int32_t canLaunch) noexcept {
    try {
        radio::Mpris media;
        const auto owner = media.deezerOwner();
        if (owner.empty()) {
            if (!canLaunch)
                return -1;
            // Flatpak looks for the proxy socket when it builds the sandbox.
            // Wake the bus first, even on desktops without a screen reader.
            Bus bus(media.connection());
            try {
                bus.connect();
            } catch (const std::runtime_error &) {
                // Transport still works on a desktop with no AT-SPI service.
                return 3;
            }
            return media.deezerOwner().empty() ? 1 : 0;
        }
        auto pid = media.pid(owner);
        if (!radio::deezerFlatpak(pid))
            return -1;
        if (media.read(owner).status == "Playing" && !media.command(owner, "Pause"))
            return -1;
        Bus bus(media.connection());
        bus.connect();
        for (int i = 0; i < 4; ++i) {
            if (i)
                std::this_thread::sleep_for(500ms);
            if (media.deezerOwner() != owner)
                return 0;
            if (bus.application(pid))
                return 0;
        }
        if (!canLaunch)
            return -1;
        const Node target{owner, player};
        auto quit = bus.property(bus.session, target, "org.mpris.MediaPlayer2", "CanQuit");
        if (!Cursor(quit).enter(DBUS_TYPE_VARIANT).get<dbus_bool_t>(DBUS_TYPE_BOOLEAN) ||
            media.deezerOwner() != owner || !radio::deezerFlatpak(media.pid(owner)))
            return -1;
        // Only address the verified unique owner. Quit can drop D-Bus before replying.
        try {
            bus.call(bus.session, target, "org.mpris.MediaPlayer2", "Quit");
        } catch (const std::runtime_error &) {
        }
        for (int i = 0; i < 30; ++i) {
            std::this_thread::sleep_for(100ms);
            auto now = media.deezerOwner();
            if (now.empty()) {
                std::this_thread::sleep_for(350ms);
                return media.deezerOwner().empty() ? 2 : 0;
            }
            if (now != owner)
                return 0;
        }
    } catch (...) {
        return -1;
    }
    return -1;
}
