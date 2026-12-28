#pragma once
#include "SpatialMix.h"
#include "SpatialParameters.h"
#include <cstdint>

namespace deezer_radio {
class SpatialProcessor {
public:
    explicit SpatialProcessor(SpatialParameters config, float rate = 44100.0f) : settings(config),
        sampleRate(std::isfinite(rate) && rate >= 8000 && rate <= 384000 ? rate : 44100.0f),
        lowPass(1.0f - std::exp(-6.2831853f * std::min(settings.cutoff, sampleRate * 0.49f) / sampleRate)) {}

    void setRadioVolume(float volume) { settings.radioVolume = std::clamp(volume, 0.0f, 2.0f); }

    bool render(const short* input, short* output, unsigned frames, StereoGain gain, int32_t mode) {
        if (!frames) return false;
        const float volume = ((mode & 1) ? settings.interior : settings.exterior) * settings.radioVolume * settings.sourceGain;
        const float duck = (mode & 4) ? settings.cinematic : ((mode & 2) ? settings.dialogue : 1.0f);
        gain = {gain.left * volume * duck, gain.right * volume * duck};
        if (quiet(gain) && quiet(previous)) {
            filtered = 0;
            return false;
        }

        const float seconds = frames / sampleRate;
        const float blend = 1.0f - std::exp(-seconds * 1000.0f / settings.fadeMs);
        const StereoGain next{previous.left + (gain.left - previous.left) * blend,
                              previous.right + (gain.right - previous.right) * blend};
        const float nextCabin = cabin + (((mode & 1) ? 1.0f : 0.0f) - cabin) * blend;
        // This convex mix is bounded by the source peak. The maximum
        // normal cabin gain (High) is 0.596, well below the safety clamp.
        for (unsigned i = 0; i < frames; ++i) {
            const float left = input ? input[2*i] / 32768.0f : 0;
            const float right = input ? input[2*i+1] / 32768.0f : 0;
            const float mono = (left + right) * 0.5f;
            filtered += (mono - filtered) * lowPass;
            const float t = float(i+1) / frames;
            const float dry = cabin + (nextCabin - cabin) * t;
            output[2*i] = pcm((filtered + (left-filtered)*dry) *
                              (previous.left + (next.left-previous.left)*t));
            output[2*i+1] = pcm((filtered + (right-filtered)*dry) *
                                (previous.right + (next.right-previous.right)*t));
        }
        previous = next;
        cabin = nextCabin;
        return true;
    }

private:
    static short pcm(float value) { return static_cast<short>(std::clamp(value, -0.94f, 0.94f) * 32767); }
    static bool quiet(StereoGain gain) { return gain.left < 0.0001f && gain.right < 0.0001f; }
    SpatialParameters settings;
    float sampleRate;
    float lowPass, filtered = 0, cabin = 0;
    StereoGain previous{};
};
}
