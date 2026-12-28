// SPDX-License-Identifier: GPL-3.0-or-later
// g++ -std=c++20 -Ishared -Ibackend -Iinclude tests/levels.cpp -o /tmp/deezer-levels
#include "SpatialProcessor.h"
#include "pipewire_audio.h"
#include <cassert>
#include <cstdio>

int main() {
    for (float db : {-5.f, 0.f, 2.5f}) {
        radio::AudioConfig config;
        deezer_radio::SpatialProcessor dsp(config.spatial, 48000);
        const float receiver = std::pow(10.f, db / 20);
        short input[960], output[960];
        auto block = [&](short value) {
            for (int i = 0; i < 960; i += 2) {
                input[i] = value;
                input[i + 1] = -value;
            }
            assert(dsp.render(input, output, 480, {receiver, receiver}, 1));
            assert(output[958] == -output[959]);
            return output[958];
        };
        for (int i = 0; i < 300; ++i)
            block(8192);
        // Even a single quiet block between loud blocks keeps the same gain.
        for (short sample : {32767, 1024, 16384, 0, 16384}) {
            auto out = block(sample);
            auto expected = sample * std::pow(10.f, (db - 7.f) / 20);
            assert(std::abs(out - expected) < 2);
        }
        auto gain = 20 * std::log10(block(32767) / 32767.f);
        std::printf("receiver %+.1f dB: %.2f dB total, %.2f LUFS nominal\n", db, gain, gain - 15);
        dsp.setRadioVolume(0);
        for (int i = 0; i < 300; ++i)
            dsp.render(input, output, 480, {receiver, receiver}, 1);
        assert(!dsp.render(input, output, 480, {receiver, receiver}, 1));
    }
}
