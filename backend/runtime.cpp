// SPDX-License-Identifier: GPL-3.0-or-later
#include "deezer_radio.h"
#include "artwork.h"
#include "controller.h"
#include "pipewire_audio.h"

#include "queue.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <filesystem>
#include <cmath>
#include <condition_variable>
#include <cstring>
#include <memory>
#include <mutex>
#include <thread>

extern "C" [[gnu::visibility("hidden")]] bool deezer_portable(bool enabled);
extern "C" [[gnu::visibility("hidden")]] bool deezer_favourite_needs_read(uint64_t serial);

namespace {
std::atomic<bool> claimed{};
void text(char *out, size_t size, const std::string& source) {
    if (!out || !size) return;
    size_t n=std::min(size-1,source.size());
    // Do not split a multibyte UTF-8 sequence at the fixed ABI buffer boundary.
    if (n<source.size()) while (n && (static_cast<unsigned char>(source[n])&0xc0)==0x80) --n;
    std::memcpy(out,source.data(),n); out[n]=0;
}
}
struct sr_runtime {
    radio::AudioConfig config;
    sr_output output;
    radio::Artwork artwork;
    radio::Queue<sr_state,128> states;
    struct Command { uint32_t value; uint64_t at, serial; };
    radio::Queue<Command,32> commands;
    std::mutex mutex, waitMutex;
    std::condition_variable wake;
    sr_info info{};
    std::atomic<bool> stop{};
    std::atomic<bool> emergencyMute{true};
    std::atomic<bool> hostPaused{};

    std::thread worker;
    uint64_t serial{};
    std::string lastOwner, lastTrack, artTrack, artUrl;
    explicit sr_runtime(radio::AudioConfig c, sr_output out) : config(std::move(c)), output(out) {
        info.size=sizeof info; info.abi=SR_ABI;
        worker=std::thread([this] { run(); });
    }
    ~sr_runtime() { stop.store(true); wake.notify_all(); if (worker.joinable()) worker.join(); }
    void publishInfo(const radio::Track& track, const radio::AudioStats& audio, const std::string& status, const std::string& owner) {
        if (lastTrack!=track.id || lastOwner!=owner) {
            ++serial;
            lastTrack=track.id;
            lastOwner=owner;
        }
        if (track.id!=artTrack || track.artwork!=artUrl) {
            artTrack=track.id; artUrl=track.artwork;
            artwork.request(artTrack, artTrack.empty() ? "" : artUrl);
        }
        std::lock_guard lock(mutex);
        info.track_serial=track.id.empty() ? 0 : serial;
        text(info.title,sizeof info.title,track.title); text(info.artist,sizeof info.artist,track.artist);
        text(info.status,sizeof info.status,status);
        info.artwork_revision=artwork.revision();
        info.position_ms=track.positionMs; info.duration_ms=track.durationMs; info.sampled_ns=track.sampledNs;
        info.playing=track.status=="Playing"; info.routed_streams=audio.routed;
        info.captured_frames=audio.captured; info.rendered_frames=audio.rendered;
        info.underruns=audio.underruns; info.overruns=audio.overruns;
    }
    void run() noexcept {
        using namespace radio;
        std::unique_ptr<Mpris> media;
        std::unique_ptr<PipeWireAudio> audio;
        sr_state state{};
        Track track;
        AudioStats audioStats;
        PlaybackPolicy policy;
        std::string owner, status="Waiting for validated game state";
        uint32_t pid{};
        bool portable=false;
        uint64_t inspected{}, inspectAgain{};
        uint64_t nextRead{}, retryAt{}, commandRetry{};
        try {
            while (!stop.load()) {
                sr_state next;
                while (states.pop(next)) state=next;
                auto effective=state;
                if (hostPaused.load()) effective.flags|=SR_PAUSED;
                const auto now=monotonicNs();
                const bool requested=(effective.flags&(SR_PORTABLE|SR_PAUSED))==SR_PORTABLE && fresh(state,now);
                if (requested!=portable) portable=deezer_portable(requested) && requested;
                if(requested && !portable) effective.flags &= ~SR_POWERED;
                try {
                    if (now>=retryAt && fresh(state,now)) {
                        if (!media) media=std::make_unique<Mpris>();
                        const bool poll=now>=nextRead;
                        if (media->changed() || poll) {
                            nextRead=now+1000000000ull;
                            auto current=media->deezerOwner();
                            if (current!=owner) {
                                audio.reset(); audioStats={}; track={}; policy.reset(); commands.discard();
                                owner.clear(); commandRetry=0;
                                if (!current.empty()) {
                                    pid=media->pid(current);
                                    if (!deezerFlatpak(pid)) throw std::runtime_error("Deezer Flatpak identity unavailable");
                                    owner=std::move(current);
                                }
                            }
                            if (!owner.empty()) track=media->read(owner);
                            else status="Waiting for Deezer Flatpak";
                        }
                        // Prepare the verified player's route while paused. Playback and
                        // the game feed still require a powered receiver tuned to Deezer.
                        if (!owner.empty()) {
                            if (!audio) audio=std::make_unique<PipeWireAudio>(config,output,&emergencyMute,&hostPaused);
                            audio->update(mixState(effective,now));
                            audioStats=audio->service(pid);
                            status=requested && !portable ? "Phone audio stream unavailable" : audioStats.status;
                            // Recheck unanswered lookups on the normal player poll. Deezer's
                            // accessible player can lag the MPRIS track change. Confirmed
                            // tracks only need the slower refresh for external edits.
                            constexpr auto prompt=SR_FOCUSED|SR_SELECTED|SR_POWERED|SR_WHEEL;
                            const bool phone=(effective.flags&(SR_PHONE|SR_PAUSED))==SR_PHONE;
                            if (!phone && (effective.flags&(prompt|SR_PAUSED))!=prompt) {
                                inspected=0;
                            } else if (output.favourite && !track.id.empty() && owner==lastOwner &&
                                       track.id==lastTrack && (serial!=inspected || now>=inspectAgain ||
                                       (poll && deezer_favourite_needs_read(serial)))) {
                                output.favourite(owner.c_str(),track.id.c_str(),serial,0);
                                inspected=serial; inspectAgain=now+10000000000ull;
                            }
                            Command queued;
                            // One bounded transport transaction per cycle; never hold shutdown
                            // behind an entire queue of synchronous D-Bus calls.
                            if (!stop.load() && commands.pop(queued)) {
                                const bool fromPhone=(queued.value&SR_PHONE_COMMAND)!=0;
                                const auto command=queued.value&~SR_PHONE_COMMAND;
                                const auto f=effective.flags;
                                constexpr uint32_t required=SR_FOCUSED|SR_SELECTED|SR_POWERED|SR_WHEEL;
                                const auto at=monotonicNs();
                                // Phone commands originate exclusively in the SDK's focused callbacks.
                                // An accepted press may be followed immediately by closing the phone.
                                const bool permitted=fromPhone ? (f&(SR_FOCUSED|SR_PAUSED))==SR_FOCUSED :
                                    (f&(required|SR_PAUSED))==required;
                                if (permitted && fresh(effective,at) &&
                                    at>=queued.at && at-queued.at<=250000000ull && !hostPaused.load() &&
                                    (serial==queued.serial || (fromPhone && track.id.empty() && queued.serial==0)) && lastOwner==owner && lastTrack==track.id) {
                                    if (command==SR_FAVOURITE) {
                                        if (output.favourite && !track.id.empty() && media->read(owner).id==track.id)
                                            output.favourite(owner.c_str(),track.id.c_str(),serial,1);
                                    } else if (fromPhone && (command==SR_PLAY || command==SR_PAUSE)) {
                                        if (command==SR_PAUSE || (f&(SR_POWERED|SR_SELECTED))==(SR_POWERED|SR_SELECTED)) {
                                            const bool play=command==SR_PLAY;
                                            if ((track.status=="Playing")==play || media->command(owner,play?"Play":"Pause")) {
                                                policy.manualTransport();
                                                track=media->read(owner);
                                            }
                                        }
                                    } else if (command==SR_NEXT || command==SR_PREVIOUS) {
                                        policy.userAction();
                                        media->command(owner,command==SR_NEXT ? "Next" : "Previous");
                                        track=media->read(owner);
                                    }
                                }
                            }
                            policy.observe(track,now);
                            const auto method=policy.update(effective,now,owner,track,true);
                            if (!stop.load() && !method.empty() && now>=commandRetry) {
                                if (media->command(owner,method)) {
                                    policy.sent(method,now,track);
                                    track=media->read(owner);
                                    policy.observe(track,monotonicNs());
                                } else {
                                    commandRetry=now+1000000000ull;
                                }
                            }
                            if (policy.pending()) nextRead=std::min<uint64_t>(nextRead,now+100000000ull);
                        } else commands.discard();
                    } else {
                        commands.discard();
                        if (audio) audio->update(mixState(effective,now));
                        if (!fresh(state,now)) status="Waiting for fresh game state; radio muted";
                    }
                } catch (const std::exception& error) {
                    // Destruction restores routes; retry without owning a previous
                    // session's pause or sending commands to a replacement player.
                    audio.reset(); media.reset(); audioStats={}; track={}; policy.reset(); owner.clear(); commands.discard();
                    status=error.what(); retryAt=now+2000000000ull; nextRead=0;
                }
                publishInfo(track,audioStats,status,owner);
                std::unique_lock lock(waitMutex);
                wake.wait_for(lock,std::chrono::milliseconds(20),[this]{return stop.load();});
            }
        } catch (...) {
            // Allocation failure must not escape a thread entry or a C ABI.
        }
        audio.reset();
        if (portable) deezer_portable(false);
    }
};
#define SR_EXPORT extern "C" __attribute__((visibility("default")))
// The mod loads before script ticks and the audio stream are available.
// Pause only the verified Flatpak. The normal worker handles later reconnects.
SR_EXPORT int32_t deezer_radio_startup_pause() {
    try {
        radio::Mpris media;
        const auto owner=media.deezerOwner();
        if (owner.empty() || !radio::deezerFlatpak(media.pid(owner))) return 0;
        if (media.read(owner).status!="Playing") return 2; // Connected, already quiet.
        return media.command(owner,"Pause") ? 1 : -1;
    } catch (...) { return -1; }
}
SR_EXPORT sr_runtime *deezer_radio_create(const char *data,const sr_output *output,char *error,uint32_t size) {
    if (error && size) error[0]=0;
    if (!data || !*data) { text(error,size,"Data directory is required"); return nullptr; }
    if (!output || !output->write || !output->flush) { text(error,size,"Game audio output is required"); return nullptr; }
    bool expected=false;
    if (!claimed.compare_exchange_strong(expected,true)) { text(error,size,"Deezer Radio is already active in this process"); return nullptr; }
    try {
        radio::AudioConfig config; config.dataDir=data;
        std::filesystem::create_directories(config.dataDir);
        return new sr_runtime(std::move(config),*output);
    } catch (const std::exception& e) { text(error,size,e.what()); }
      catch (...) { text(error,size,"Cannot create Deezer Radio runtime"); }
    claimed.store(false); return nullptr;
}
SR_EXPORT uint64_t deezer_radio_now() { return radio::monotonicNs(); }
SR_EXPORT void deezer_radio_set_fetch(deezer_fetch_fn fetch) { radio::setArtworkFetch(fetch); }
SR_EXPORT void deezer_radio_set_pause(sr_runtime *runtime,int32_t paused) {
    if (runtime && runtime->hostPaused.exchange(paused!=0)!=(paused!=0) && paused)
        runtime->output.flush(runtime->output.context);
}
SR_EXPORT int32_t deezer_radio_publish(sr_runtime *runtime,const sr_state *state) {
    if (!runtime || !state || state->size<sizeof(sr_state) || state->abi!=SR_ABI) return -1;
    const bool mute=!(state->flags&SR_VALID) || !(state->flags&SR_POWERED) || (state->flags&SR_PAUSED);
    if (mute && !runtime->emergencyMute.exchange(true)) runtime->output.flush(runtime->output.context);

    if (!runtime->states.push(*state)) return -2;
    if (!mute) runtime->emergencyMute.store(false);
    return 0;
}
SR_EXPORT int32_t deezer_radio_command(sr_runtime *runtime,uint32_t command,uint64_t serial) {
    const uint32_t method = command & ~SR_PHONE_COMMAND;
    if (!runtime || method < SR_NEXT || method > ((command & SR_PHONE_COMMAND) ? SR_PAUSE : SR_FAVOURITE)) return -1;
    return runtime->commands.push({command,radio::monotonicNs(),serial}) ? 0 : -2;
}
SR_EXPORT int32_t deezer_radio_info(sr_runtime *runtime,sr_info *info) {
    if (!runtime || !info || info->size<sizeof(sr_info) || info->abi!=SR_ABI) return -1;
    try {
        std::unique_lock lock(runtime->mutex,std::try_to_lock);
        if (!lock.owns_lock()) return -2;
        *info=runtime->info; return 0;
    } catch (...) { return -1; }
}
SR_EXPORT size_t deezer_radio_artwork(sr_runtime *runtime,uint64_t revision,unsigned char *bytes,size_t capacity) {
    if (!runtime) return 0;
    try { return runtime->artwork.copy(revision,bytes,capacity); } catch (...) { return 0; }
}
SR_EXPORT void deezer_radio_destroy(sr_runtime *runtime) {
    if (runtime) { delete runtime; claimed.store(false); }
}
