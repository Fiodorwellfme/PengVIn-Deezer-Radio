// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <string>
#include <vector>
namespace radio {
struct Playlist { std::string id, name, art; };
std::vector<Playlist> playlists();
bool playPlaylist(const std::string& id, bool activate=true);
}
