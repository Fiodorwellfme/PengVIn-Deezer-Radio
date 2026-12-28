// SPDX-License-Identifier: GPL-3.0-or-later
// Talk directly to AT-SPI. No global toolkit switch, screen reader or Python bindings.
#include "mpris.h"
#include "pipewire_audio.h"
#include <algorithm>
#include <chrono>
#include <dbus/dbus.h>
#include <deque>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string_view>
#include <thread>

namespace {
using namespace std::chrono_literals;
using Clock = std::chrono::steady_clock;
using Message = std::unique_ptr<DBusMessage, decltype(&dbus_message_unref)>;
constexpr auto accessible = "org.a11y.atspi.Accessible";
constexpr auto action = "org.a11y.atspi.Action";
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

struct Bus {
    DBusConnection *session;
    DBusConnection *spi{};
    Clock::time_point deadline = Clock::now() + 3500ms;
    explicit Bus(DBusConnection *session) : session(session) {}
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
        if (Clock::now() >= deadline || !bus || !dbus_validate_bus_name(n.bus.c_str(), nullptr) ||
            !dbus_validate_path(n.path.c_str(), nullptr))
            throw std::runtime_error("Desktop unavailable");
        Message msg(dbus_message_new_method_call(n.bus.c_str(), n.path.c_str(), iface, method),
                    dbus_message_unref);
        if (!msg || !dbus_message_append_args(msg.get(), args..., DBUS_TYPE_INVALID))
            throw std::bad_alloc();
        Message reply(dbus_connection_send_with_reply_and_block(bus, msg.get(), 400, nullptr),
                      dbus_message_unref);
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
    void children(const Node &n, std::deque<Node> &queue, bool registry = false) {
        auto reply = call(spi, n, accessible, "GetChildren");
        auto rows = Cursor(reply).enter(DBUS_TYPE_ARRAY);
        for (int i = 0; rows.more() && i < 96 && queue.size() < 512; ++i) {
            auto row = rows.enter(DBUS_TYPE_STRUCT);
            Node child{row.str(), row.str(DBUS_TYPE_OBJECT_PATH)};
            if ((registry && child.bus.starts_with(':')) || child.bus == n.bus)
                queue.push_back(child);
        }
        if (registry && rows.more())
            throw std::runtime_error("Incomplete registry");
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
    Node bar(const Node &app) {
        std::deque<Node> q{app};
        for (int i = 0; !q.empty() && i < 256; ++i) {
            auto n = q.front();
            q.pop_front();
            auto reply = call(spi, n, accessible, "GetAttributes");
            auto rows = Cursor(reply).enter(DBUS_TYPE_ARRAY);
            while (rows.more()) {
                auto row = rows.enter(DBUS_TYPE_DICT_ENTRY);
                if (row.str() == "id" && row.str() == "page_player")
                    return n;
            }
            children(n, q);
        }
        throw std::runtime_error("No player bar");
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
        auto bar = bus.bar(*app);
        auto b = find(bus, bar, track);
        int32_t press = bus.pressIndex(b.node);
        auto current = [&] { return media.deezerOwner() == owner && media.read(owner).id == id; };
        if (press < 0 || !current() || saved(fold(bus.name(b.node))) != b.state)
            return -2;
        if (!toggle)
            return b.state;
        auto r = bus.call(bus.spi, b.node, action, "DoAction", DBUS_TYPE_INT32, &press);
        if (!Cursor(r).get<dbus_bool_t>(DBUS_TYPE_BOOLEAN))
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
