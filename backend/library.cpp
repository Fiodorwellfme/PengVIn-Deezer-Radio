// SPDX-License-Identifier: GPL-3.0-or-later
#include "playlists.h"

using Append = void (*)(void *, const char *, const char *, const char *);
extern "C" bool deezer_library(void *ctx, Append append) noexcept {
    try {
        for (auto &row : radio::playlists())
            append(ctx, row.id.c_str(), row.name.c_str(), row.art.c_str());
        return true;
    } catch (...) {
        return false;
    }
}
extern "C" bool deezer_listen(const char *id) noexcept {
    try {
        return radio::playPlaylist(id);
    } catch (...) {
        return false;
    }
}
