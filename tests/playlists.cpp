// SPDX-License-Identifier: GPL-3.0-or-later
#include "playlists.h"
#include <cassert>
#include <cstdint>
#include <unistd.h>

namespace radio {
// Only the parent fixture may stand in for the Flatpak on this private bus.
bool deezerFlatpak(uint32_t pid) { return pid == static_cast<uint32_t>(getppid()); }
}
extern "C" bool deezer_listen(const char *) noexcept;

int main() {
    auto entries = radio::playlists();
    assert(entries.size() == 3 && entries[0].name == entries[1].name);
    assert(!deezer_listen("99")); // Missing ID, even with multiple identical names.
    assert(deezer_listen("43"));  // Ordinary playlist, wrapped header.
    assert(!deezer_listen("44")); // Unexpected action must never be clicked.
    assert(deezer_listen("44"));  // Direct header after a page replacement.
    assert(deezer_listen("44"));  // Paused playlist offers Resume.
}
