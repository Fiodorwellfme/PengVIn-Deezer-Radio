// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <string>
#include <vector>
#include <cstdint>

struct DBusConnection;
namespace radio {
struct Track { std::string title, artist, status, id, artwork, url; bool control{}, next{}, previous{}, play{}, pause{}; std::vector<std::string> artists; uint64_t positionMs{}, durationMs{}, sampledNs{}; };
class Mpris {
    DBusConnection *bus_{};
public:
    Mpris();
    ~Mpris();
    Mpris(const Mpris&) = delete;
    Mpris& operator=(const Mpris&) = delete;
    DBusConnection* connection() const { return bus_; }
    std::string deezerOwner();
    std::string owner(const std::string& player);
    uint32_t pid(const std::string& owner);
    bool changed(); // Nonblocking signal drain; throws on disconnect.
    Track read(const std::string& player);
    bool command(const std::string& player, const std::string& method);
};
}
