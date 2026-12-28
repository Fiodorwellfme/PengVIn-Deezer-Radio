// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "controller.h"
#include <memory>
#include <atomic>
#include <string>
#include <filesystem>
#include "SpatialParameters.h"
namespace radio {
struct AudioConfig {
    deezer_radio::SpatialParameters spatial;
    std::filesystem::path dataDir;
    // Only the game's slider controls cabin/headphone gain. Keep the relative
    // exterior attenuation, without the former private radio-volume multiplier.
    AudioConfig() {
        spatial.interior=1.f; spatial.exterior=.55f/.65f;
        // Cabin reference, +1 dB over the original 0.05 RMS calibration.
        // Apply the shared game slider and receiver gain after normalization.
        spatial.targetRms=.05610092f;
        // Allow quiet masters up to +10 dB, with silence gating and peak
        // protection in the processor. Receiver volume stays independent.
        spatial.minNormalizationGain=.05f; spatial.maxNormalizationGain=3.16227766f;
    }
};
struct AudioStats {
    uint64_t captured{}, rendered{}, underruns{}, overruns{};
    uint32_t routed{};
    std::string status;
    uint32_t reasserted{}; // Watchdog re-applications for the routed streams.
};
// All public methods called by the desktop worker only. PipeWire callbacks own
// graph state under its thread-loop lock; realtime processing never takes it.
class PipeWireAudio {
    struct Impl;
    std::unique_ptr<Impl> impl_;
public:
    explicit PipeWireAudio(const AudioConfig&, sr_output, const std::atomic<bool> *emergencyMute = nullptr, const std::atomic<bool> *hostPaused = nullptr);
    ~PipeWireAudio();
    PipeWireAudio(const PipeWireAudio&) = delete;
    void update(MixState);
    AudioStats service(uint32_t playerPid);
};
// True only when the PID is in the observed Deezer Flatpak app instance.
bool deezerFlatpak(uint32_t pid);
}
