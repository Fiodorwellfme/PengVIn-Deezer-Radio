// SPDX-License-Identifier: GPL-3.0-or-later
#include "pipewire_audio.h"
#include "queue.h"
#include "SpatialProcessor.h"
#include <pipewire/pipewire.h>
#include <pipewire/extensions/metadata.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/port-config.h>
#include <spa/param/props.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <charconv>
#include <cstring>
#include <string_view>
#include <cstdio>
#include <fstream>
#include <map>
#include <mutex>
#include <optional>
#include <set>
#include <vector>
#include <stdexcept>
#include <unistd.h>
#include <fcntl.h>
#include <sys/file.h>
#include <iomanip>
#include <sstream>
#include <filesystem>

namespace radio {
namespace {
constexpr uint32_t rate = 48000;
struct VolumeLimits {
    float min{}, max{};
    bool operator==(const VolumeLimits&) const = default;
    bool valid() const { return std::isfinite(min) && std::isfinite(max) && min>=0 && min<=max && max<=10; }
};
constexpr VolumeLimits unity{1,1};
uint32_t integer(const std::string& s) {
    uint32_t value{}; const auto r = std::from_chars(s.data(), s.data()+s.size(), value);
    return r.ec == std::errc{} && r.ptr == s.data()+s.size() ? value : 0;
}
constexpr std::string_view deezerApp="dev.aunetx.deezer";
struct FlatpakIdentity { std::string app, instance; bool valid() const { return app==deezerApp && integer(instance)!=0; } };
std::string scopePrefix() {
    const auto uid=std::to_string(getuid());
    return "/user.slice/user-"+uid+".slice/user@"+uid+".service/app.slice/app-flatpak-"+
        std::string(deezerApp)+"-";
}
FlatpakIdentity flatpakIdentity(uint32_t pid) {
    FlatpakIdentity result;
    if (!pid) return result;
    std::ifstream info("/proc/"+std::to_string(pid)+"/root/.flatpak-info");
    // PengVIn creates a user namespace for its offline game process. There
    // /proc/<other>/root is inaccessible even for our own desktop session.
    // Bind the bus proxy to its exact systemd scope and Flatpak instance record.
    std::string instance;
    if (!info) {
        std::ifstream groups("/proc/"+std::to_string(pid)+"/cgroup");
        const auto prefix="0::"+scopePrefix();
        std::string group;
        if (!std::getline(groups,group) || !group.starts_with(prefix) || !group.ends_with(".scope"))
            return {};
        instance=group.substr(prefix.size(),group.size()-prefix.size()-6);
        if (!integer(instance)) return {};
        info.open("/run/user/"+std::to_string(getuid())+"/.flatpak/"+instance+"/info");
    }
    std::string line, section;
    while (std::getline(info,line)) {
        if (!line.empty() && line.front()=='[') section=line;
        else if (section=="[Application]" && line.starts_with("name=")) result.app=line.substr(5);
        else if (section=="[Instance]" && line.starts_with("instance-id=")) result.instance=line.substr(12);
    }
    if (!instance.empty() && result.instance!=instance) return {};
    return result;
}
std::vector<uint32_t> namespacePids(uint32_t pid) {
    std::ifstream status("/proc/"+std::to_string(pid)+"/status");
    std::string line;
    while (std::getline(status,line)) if (line.starts_with("NSpid:")) {
        std::istringstream values(line.substr(6)); std::vector<uint32_t> out; uint32_t value{};
        while (values>>value) out.push_back(value);
        return out;
    }
    return {pid};
}
bool sameDeezerInstance(uint32_t streamPid, const FlatpakIdentity& player) {
    if (!player.valid() || !streamPid) return false;
    const auto stream=flatpakIdentity(streamPid);
    if (stream.valid()) return stream.app==player.app && stream.instance==player.instance;
    // PipeWire-Pulse exposes inner namespace PIDs. Resolve them only within
    // processes belonging to this exact app instance; never infer identity by name alone.
    std::ifstream cgroup("/sys/fs/cgroup"+scopePrefix()+player.instance+".scope/cgroup.procs");
    uint32_t hostPid{};
    while (cgroup>>hostPid) {
        const auto ids=namespacePids(hostPid);
        if (ids.size()<2 || ids.back()!=streamPid) continue;
        const auto candidate=flatpakIdentity(hostPid);
        if (candidate.valid() && candidate.instance==player.instance) return true;
    }
    return false;
}
struct LoopLock {
    pw_thread_loop *loop;
    explicit LoopLock(pw_thread_loop *p) : loop(p) { pw_thread_loop_lock(loop); }
    ~LoopLock() { pw_thread_loop_unlock(loop); }
};
}
struct PipeWireAudio::Impl {
    AudioConfig config;
    pw_thread_loop *loop{};
    pw_context *context{};
    pw_core *core{};
    pw_registry *registry{};
    pw_metadata *metadata{};
    uint32_t metadataId{PW_ID_ANY};
    pw_stream *capture{};
    sr_output output;
    spa_hook coreListener{}, registryListener{}, metadataListener{}, captureListener{};
    bool started{}, failed{}, recovered{};
    uint32_t cookie{};
    struct JournalLock {
        int fd{-1};
        ~JournalLock() { if (fd>=0) close(fd); }
    } journalLock;
    std::string failure, sinkName;
    int syncSequence{};
    bool synchronized{};
    struct Value { std::string type, text; };
    struct Node {
        pw_node *proxy{};
        spa_hook listener{};
        pw_thread_loop *loop{};
        std::map<std::string,std::string> props;
        std::optional<VolumeLimits> limits;
        ~Node() { if (proxy) { spa_hook_remove(&listener); pw_proxy_destroy(reinterpret_cast<pw_proxy*>(proxy)); } }
    };
    struct Client {
        pw_client *proxy{};
        spa_hook listener{};
        uint32_t pid{};
        bool wireplumber{};
        ~Client() { if (proxy) { spa_hook_remove(&listener); pw_proxy_destroy(reinterpret_cast<pw_proxy*>(proxy)); } }
    };
    struct Route {
        std::string serial, target;
        std::optional<Value> original;
        bool confirmed{}, abandoned{}, legacyOverride{};
        std::optional<VolumeLimits> volume;
        bool volumeConfirmed{};
        // Watchdog: when target.object was last written, and since when a
        // confirmed route has had no link into the capture sink.
        uint64_t requested{}, unlinkedSince{};
        unsigned reasserted{};
    };
    std::map<uint32_t,std::unique_ptr<Node>> nodes;
    std::map<uint32_t,std::unique_ptr<Client>> clients;
    uint64_t nextIdentityCheck{};
    std::set<uint32_t> instanceMatches;
    FlatpakIdentity playerIdentity;
    std::map<uint32_t,std::optional<Value>> targets;
    std::map<uint32_t,Route> routes;
    std::map<uint32_t,std::pair<uint32_t,uint32_t>> links;
    // Without WirePlumber nothing acts on target.object, so the radio links the player's ports to
    // its private sink itself. Those links belong to this client and vanish with it.
    struct Port { uint32_t node{}; bool output{}; std::string channel; };
    std::map<uint32_t,Port> ports;
    struct NativeRoute {
        std::string serial;
        std::vector<pw_proxy*> links;
        std::optional<VolumeLimits> volume;
        bool volumeConfirmed{};
        uint64_t requested{};
        unsigned remade{};
        bool configured{};
        ~NativeRoute() { for (auto *link:links) pw_proxy_destroy(link); }
        NativeRoute()=default;
        NativeRoute(const NativeRoute&)=delete;
        NativeRoute& operator=(const NativeRoute&)=delete;
    };
    std::map<uint32_t,std::unique_ptr<NativeRoute>> native;
    bool sinkConfigured{};
    std::set<uint32_t> evicted;
    Queue<MixState,128> states;
    MixState current;
    deezer_radio::SpatialProcessor dsp;
    std::array<short,8192*2> input{}, processed{};
    std::array<float,8192*2> samples{};
    std::atomic<uint64_t> captured{}, rendered{}, underruns{}, overruns{};
    static_assert(std::atomic<uint64_t>::is_always_lock_free);
    std::atomic<bool> routeReady{false};
    std::atomic<bool> streamError{false};
    std::atomic<bool> hardMute{true};
    const std::atomic<bool> *emergencyMute{}, *hostPaused{};
    explicit Impl(const AudioConfig& c, sr_output out, const std::atomic<bool> *mute, const std::atomic<bool> *paused) : config(c), output(out), dsp(c.spatial, rate), emergencyMute(mute), hostPaused(paused) {
        static std::once_flag init;
        std::call_once(init, [] { pw_init(nullptr, nullptr); });
        static std::atomic<uint32_t> instance{};
        sinkName = "deezer-radio.silent." + std::to_string(getpid()) + "." + std::to_string(instance++);
    }
    ~Impl() {
        if (started) {
            { LoopLock lock(loop); restore(); roundtrip(); waitRestored(); }
            pw_thread_loop_stop(loop);
        }
        if (capture) pw_stream_destroy(capture);
        output.flush(output.context);
        native.clear();
        nodes.clear();
        clients.clear();
        if (metadata) { spa_hook_remove(&metadataListener); pw_proxy_destroy(reinterpret_cast<pw_proxy*>(metadata)); }
        if (registry) { spa_hook_remove(&registryListener); pw_proxy_destroy(reinterpret_cast<pw_proxy*>(registry)); }
        if (core) { spa_hook_remove(&coreListener); pw_core_disconnect(core); }
        if (context) pw_context_destroy(context);
        if (loop) pw_thread_loop_destroy(loop);
    }
    void roundtrip() {
        if (!core || failed) return;
        synchronized = false;
        syncSequence = pw_core_sync(core, PW_ID_CORE, 0);
        timespec deadline{}; pw_thread_loop_get_time(loop, &deadline, 1000000000);
        while (!synchronized && !failed)
            if (pw_thread_loop_timed_wait_full(loop, &deadline) < 0) break;
    }
    static void coreInfo(void *data, const pw_core_info *info) {
        static_cast<Impl*>(data)->cookie=info->cookie;
    }
    static void coreDone(void *data, uint32_t id, int seq) {
        auto& self = *static_cast<Impl*>(data);
        if (id == PW_ID_CORE && seq == self.syncSequence) { self.synchronized = true; pw_thread_loop_signal(self.loop, false); }
    }
    static void coreError(void *data, uint32_t, int, int, const char *) {
        auto& self = *static_cast<Impl*>(data);
        self.failed = true; self.failure = "PipeWire connection or graph operation failed";
        self.routeReady.store(false); pw_thread_loop_signal(self.loop, false);
    }
    static void nodeInfo(void *data, const pw_node_info *info) {
        auto& node = *static_cast<Node*>(data);
        if (info->props) {
            const spa_dict_item *item;
            spa_dict_for_each(item, info->props) node.props[item->key] = item->value;
        }
    }
    static void nodeParam(void *data, int, uint32_t id, uint32_t, uint32_t, const spa_pod *param) {
        auto& node=*static_cast<Node*>(data);
        if (id!=SPA_PARAM_Props || !param) return;
        const auto *params=spa_pod_find_prop(param,nullptr,SPA_PROP_params);
        if (!params || !spa_pod_is_struct(&params->value)) return;
        VolumeLimits limits; bool haveMin=false,haveMax=false;
        const char *key=nullptr; bool value=false;
        // SPA_POD_STRUCT_FOREACH, spelled out: in PipeWire 1.0's headers (Ubuntu 24.04) the macro
        // assigns a void* to the iterator, which C++ refuses.
        const void *body=SPA_POD_BODY_CONST(&params->value);
        const uint32_t size=SPA_POD_BODY_SIZE(&params->value);
        for (auto *item=static_cast<const spa_pod*>(body); spa_pod_is_inside(body,size,item);
             item=static_cast<const spa_pod*>(spa_pod_next(item))) {
            if (!value) { key=nullptr; spa_pod_get_string(item,&key); }
            else if (key && !std::strcmp(key,"channelmix.min-volume")) haveMin=spa_pod_get_float(item,&limits.min)==0;
            else if (key && !std::strcmp(key,"channelmix.max-volume")) haveMax=spa_pod_get_float(item,&limits.max)==0;
            value=!value;
        }
        node.limits=haveMin && haveMax && limits.valid() ? std::optional<VolumeLimits>{limits} : std::nullopt;
        pw_thread_loop_signal(node.loop,false);
    }
    static bool setLimits(Node& node, VolumeLimits limits) {
        uint8_t bytes[256]; spa_pod_builder b=SPA_POD_BUILDER_INIT(bytes,sizeof bytes);
        spa_pod_frame object,params;
        spa_pod_builder_push_object(&b,&object,SPA_TYPE_OBJECT_Props,SPA_PARAM_Props);
        spa_pod_builder_prop(&b,SPA_PROP_params,0);
        spa_pod_builder_push_struct(&b,&params);
        spa_pod_builder_string(&b,"channelmix.min-volume"); spa_pod_builder_float(&b,limits.min);
        spa_pod_builder_string(&b,"channelmix.max-volume"); spa_pod_builder_float(&b,limits.max);
        spa_pod_builder_pop(&b,&params);
        const auto *param=static_cast<const spa_pod*>(spa_pod_builder_pop(&b,&object));
        return pw_node_set_param(node.proxy,SPA_PARAM_Props,0,param)>=0;
    }
    void restoreVolume(uint32_t id, const Route& route) {
        const auto node=nodes.find(id);
        if (!route.volume || node==nodes.end() || node->second->props[PW_KEY_OBJECT_SERIAL]!=route.serial) return;
        if (node->second->limits==unity) setLimits(*node->second,*route.volume);
    }
    static void clientInfo(void *data, const pw_client_info *info) {
        if (!info->props) return;
        // Native PipeWire streams may omit application.process.id. The server
        // authenticates their owning client's PID; never infer it from a name.
        const auto *pid=spa_dict_lookup(info->props,PW_KEY_SEC_PID);
        auto& client=*static_cast<Client*>(data);
        client.pid=pid ? integer(pid) : 0;
        const auto *name=spa_dict_lookup(info->props,PW_KEY_APP_NAME);
        // "WirePlumber", or with its profile: "WirePlumber (policy)", "WirePlumber [export]".
        client.wireplumber=name && std::string_view(name).starts_with("WirePlumber");
    }
    static void global(void *data, uint32_t id, uint32_t, const char *type, uint32_t version, const spa_dict *props) {
        auto& self = *static_cast<Impl*>(data);
        // Non-realtime callbacks may allocate. Never let an exception cross C.
        try {
            if (!std::strcmp(type, PW_TYPE_INTERFACE_Node)) {
                auto node = std::make_unique<Node>();
                node->loop=self.loop;
                if (props) { const spa_dict_item *item; spa_dict_for_each(item, props) node->props[item->key] = item->value; }
                node->proxy = static_cast<pw_node*>(pw_registry_bind(self.registry,id,type,std::min(version,uint32_t(PW_VERSION_NODE)),0));
                if (!node->proxy) return;
                static const auto events = [] { pw_node_events e{}; e.version=PW_VERSION_NODE_EVENTS; e.info=nodeInfo; e.param=nodeParam; return e; }();
                pw_node_add_listener(node->proxy, &node->listener, &events, node.get());
                if (node->props[PW_KEY_MEDIA_CLASS]=="Stream/Output/Audio") {
                    uint32_t param=SPA_PARAM_Props;
                    pw_node_subscribe_params(node->proxy,&param,1);
                }
                self.nodes.emplace(id, std::move(node));
            } else if (!std::strcmp(type, PW_TYPE_INTERFACE_Client)) {
                auto client=std::make_unique<Client>();
                client->proxy=static_cast<pw_client*>(pw_registry_bind(self.registry,id,type,std::min(version,uint32_t(PW_VERSION_CLIENT)),0));
                if (!client->proxy) return;
                static const auto events=[] { pw_client_events e{}; e.version=PW_VERSION_CLIENT_EVENTS; e.info=clientInfo; return e; }();
                pw_client_add_listener(client->proxy,&client->listener,&events,client.get());
                self.clients.emplace(id,std::move(client));
            } else if (!std::strcmp(type, PW_TYPE_INTERFACE_Metadata) && props && !self.metadata) {
                const char *name = spa_dict_lookup(props, PW_KEY_METADATA_NAME);
                if (!name || std::strcmp(name,"default")) return;
                self.metadata = static_cast<pw_metadata*>(pw_registry_bind(self.registry,id,type,std::min(version,uint32_t(PW_VERSION_METADATA)),0));
                if (!self.metadata) return;
                self.metadataId = id;
                static const pw_metadata_events events{PW_VERSION_METADATA_EVENTS, metadataProperty};
                pw_metadata_add_listener(self.metadata, &self.metadataListener, &events, &self);
            } else if (!std::strcmp(type, PW_TYPE_INTERFACE_Port) && props) {
                const char *node=spa_dict_lookup(props,PW_KEY_NODE_ID), *direction=spa_dict_lookup(props,PW_KEY_PORT_DIRECTION);
                const char *monitor=spa_dict_lookup(props,PW_KEY_PORT_MONITOR), *channel=spa_dict_lookup(props,PW_KEY_AUDIO_CHANNEL);
                if (node && direction && !(monitor && !std::strcmp(monitor,"true")))
                    self.ports[id]={integer(node),!std::strcmp(direction,"out"),channel ? channel : ""};
            } else if (!std::strcmp(type, PW_TYPE_INTERFACE_Link) && props) {
                const char *in=spa_dict_lookup(props,PW_KEY_LINK_INPUT_NODE), *out=spa_dict_lookup(props,PW_KEY_LINK_OUTPUT_NODE);
                if (in && out) self.links[id] = {integer(out),integer(in)};
            }
        } catch (...) { self.failed=true; self.routeReady.store(false); }
    }
    static void removed(void *data, uint32_t id) {
        auto& self = *static_cast<Impl*>(data);
        self.instanceMatches.erase(id); self.nextIdentityCheck=0; self.nodes.erase(id); self.clients.erase(id); self.targets.erase(id); self.routes.erase(id); self.links.erase(id); self.evicted.erase(id);
        self.ports.erase(id); self.native.erase(id);
        self.instanceMatches.erase(id);
        pw_thread_loop_signal(self.loop,false);
        if (id == self.metadataId) {
            self.failed = true; self.routeReady.store(false);
        }
    }
    static int metadataProperty(void *data, uint32_t id, const char *key, const char *type, const char *value) {
        auto& self = *static_cast<Impl*>(data);
        try {
            if (!key || !std::strcmp(key,"target.object")) {
                self.targets[id] = value ? std::optional<Value>{{type ? type : "",value}} : std::nullopt;
                if (auto it=self.routes.find(id); it!=self.routes.end()) {
                    auto& route = it->second;
                    if (value && route.target == value) {
                        if (route.legacyOverride) pw_metadata_set_property(self.metadata,id,"target.object",nullptr,nullptr);
                        else route.confirmed=true;
                    }
                    else if (route.confirmed) { route.abandoned=true; self.routeReady.store(false); self.restoreVolume(id,route); }
                }
            }
            // pavucontrol may move streams using legacy target.node instead.
            if (key && !std::strcmp(key,"target.node")) {
                if (auto it=self.routes.find(id); it!=self.routes.end() && !it->second.abandoned) {
                    it->second.abandoned=true; it->second.legacyOverride=true; self.routeReady.store(false);
                    self.restoreVolume(id,it->second);
                    // target.object takes precedence over target.node. Remove only
                    // our override; restoring the old value would mask the user's move.
                    const auto current=self.targets.find(id);
                    if (current!=self.targets.end() && current->second && current->second->text==it->second.target)
                        pw_metadata_set_property(self.metadata,id,"target.object",nullptr,nullptr);
                }
            }
        } catch (...) { self.failed=true; self.routeReady.store(false); }
        pw_thread_loop_signal(self.loop,false);
        return 0;
    }
    static void streamState(void *data, pw_stream_state, pw_stream_state state, const char *) {
        if (state == PW_STREAM_STATE_ERROR) static_cast<Impl*>(data)->streamError.store(true);
    }
    static void captureProcess(void *data) noexcept {
        auto& self = *static_cast<Impl*>(data);
        auto *buffer = pw_stream_dequeue_buffer(self.capture);
        if (!buffer) return;
        auto *b=buffer->buffer;
        if (b->n_datas && b->datas[0].data && b->datas[0].chunk) {
            auto& d=b->datas[0];
            const auto offset=std::min(d.chunk->offset,d.maxsize);
            const auto bytes=std::min(d.chunk->size,d.maxsize-offset);
            if (d.chunk->stride == 4 || d.chunk->stride == 0) {
                const auto *samples=static_cast<const char*>(d.data)+offset;
                self.render(samples,bytes/4);
                self.captured.fetch_add(bytes/4,std::memory_order_relaxed);
            }
        }
        pw_stream_queue_buffer(self.capture,buffer);
    }
    void render(const char *source, uint32_t frames) noexcept {
        MixState next;
        while (states.pop(next)) current=next;
        const auto now=monotonicNs();
        const bool mute=current.hardMute || hardMute.load(std::memory_order_relaxed) ||
            (emergencyMute && emergencyMute->load(std::memory_order_relaxed)) ||
            (hostPaused && hostPaused->load(std::memory_order_relaxed)) ||
            !routeReady.load(std::memory_order_relaxed) || now<current.time || now-current.time>current.lifetime;
        if (mute) {
            output.flush(output.context);
            dsp=deezer_radio::SpatialProcessor(config.spatial,rate);
            return;
        }
        // Capture and the host stream both use 48 kHz. PipeWire performs device
        // conversion; no second desktop playback stream or clock is needed.
        for (uint32_t offset=0; offset<frames;) {
            const auto count=std::min<uint32_t>(8192,frames-offset);
            std::memcpy(input.data(),source+offset*4,count*4);
            dsp.setRadioVolume(current.volume);
            if (!dsp.render(input.data(),processed.data(),count,current.gain,current.mode))
                std::fill_n(processed.data(),count*2,short{});
            for (uint32_t i=0;i<count*2;++i) samples[i]=processed[i]/32768.f;
            const auto written=std::min<size_t>(count*2,output.write(output.context,samples.data(),count*2));
            rendered.fetch_add(written/2,std::memory_order_relaxed);
            overruns.fetch_add(count-written/2,std::memory_order_relaxed);
            offset+=count;
        }
    }
    void makeStream() {
        auto *props=pw_properties_new(PW_KEY_APP_NAME,"Deezer Radio", PW_KEY_MEDIA_TYPE,"Audio",
            PW_KEY_MEDIA_CATEGORY,"Capture", PW_KEY_MEDIA_ROLE,"Music",
            PW_KEY_NODE_NAME,sinkName.c_str(), PW_KEY_NODE_DESCRIPTION,"Deezer Radio (private capture)",
            PW_KEY_MEDIA_CLASS,"Audio/Sink", PW_KEY_NODE_AUTOCONNECT,"false",
            PW_KEY_NODE_VIRTUAL,"true", PW_KEY_NODE_LATENCY,"512/48000",
            "priority.session","0", "node.want-driver","true", "object.linger","false", nullptr);
        if (!props) throw std::runtime_error("PipeWire properties allocation failed");
        capture=pw_stream_new(core,"Deezer Radio Capture",props);
        if (!capture) throw std::runtime_error("PipeWire stream allocation failed");
        static const auto events=[] { pw_stream_events e{}; e.version=PW_VERSION_STREAM_EVENTS; e.state_changed=streamState; e.process=captureProcess; return e; }();
        pw_stream_add_listener(capture,&captureListener,&events,this);
        uint8_t storage[1024]; spa_pod_builder builder=SPA_POD_BUILDER_INIT(storage,sizeof storage);
        spa_audio_info_raw format{}; format.format=SPA_AUDIO_FORMAT_S16; format.rate=rate; format.channels=2;
        format.position[0]=SPA_AUDIO_CHANNEL_FL; format.position[1]=SPA_AUDIO_CHANNEL_FR;
        const spa_pod *params[]={spa_format_audio_raw_build(&builder,SPA_PARAM_EnumFormat,&format)};
        // The host's PCM writer may take its queue lock: run on the PipeWire
        // main loop instead of its real-time data thread.
        if (pw_stream_connect(capture,PW_DIRECTION_INPUT,PW_ID_ANY,PW_STREAM_FLAG_MAP_BUFFERS,params,1)<0)
            throw std::runtime_error("PipeWire capture connection failed");
    }
    void start() {
        if (!config.dataDir.empty()) {
            journalLock.fd=open((config.dataDir/"routes.lock").c_str(),O_CREAT|O_RDWR|O_CLOEXEC|O_NOFOLLOW,0600);
            if (journalLock.fd<0 || flock(journalLock.fd,LOCK_EX|LOCK_NB)<0)
                throw std::runtime_error("Another radio instance owns the route recovery journal");
        }
        loop=pw_thread_loop_new("deezer-radio",nullptr);
        if (!loop) throw std::runtime_error("Cannot create PipeWire loop");
        context=pw_context_new(pw_thread_loop_get_loop(loop),nullptr,0);
        if (!context) throw std::runtime_error("Cannot create PipeWire context");
        core=pw_context_connect(context,nullptr,0);
        if (!core) throw std::runtime_error("Cannot connect to PipeWire");
        static const auto coreEvents=[] { pw_core_events e{}; e.version=PW_VERSION_CORE_EVENTS; e.info=coreInfo; e.done=coreDone; e.error=coreError; return e; }();
        pw_core_add_listener(core,&coreListener,&coreEvents,this);
        registry=pw_core_get_registry(core,PW_VERSION_REGISTRY,0);
        if (!registry) throw std::runtime_error("Cannot get PipeWire registry");
        static const pw_registry_events registryEvents{PW_VERSION_REGISTRY_EVENTS,global,removed};
        pw_registry_add_listener(registry,&registryListener,&registryEvents,this);
        makeStream();
        if (pw_thread_loop_start(loop)<0) throw std::runtime_error("Cannot start PipeWire loop");
        started=true;
        LoopLock lock(loop); roundtrip(); roundtrip(); // Registry, then bound object properties.
        if (failed || !synchronized) throw std::runtime_error("PipeWire startup timed out or failed");
    }
    void journal() {
        if (config.dataDir.empty()) return;
        const auto tmp=config.dataDir/"routes.tmp";
        { std::ofstream out(tmp);
          out << cookie << '\n';
          // Native routes only need their player volume restored after a crash: their links
          // die with this client. "native" never matches a target.object value.
          for (const auto& [id,r]:native) {
              (void)id; if (!r->volume) continue;
              out << std::quoted(r->serial) << ' ' << std::quoted("native") << " 0 \"\" \"\" 1 "
                  << r->volume->min << ' ' << r->volume->max << '\n';
          }
          for (const auto& [id,r]:routes) {
              (void)id; if (r.abandoned && !r.volume) continue;
              out << std::quoted(r.serial) << ' ' << std::quoted(r.target) << ' ' << bool(r.original) << ' '
                  << std::quoted(r.original ? r.original->type : "") << ' '
                  << std::quoted(r.original ? r.original->text : "") << ' ' << bool(r.volume) << ' '
                  << (r.volume ? r.volume->min : 0) << ' ' << (r.volume ? r.volume->max : 0) << '\n';
          }
          out.flush(); if (!out) throw std::runtime_error("Cannot write audio route recovery journal"); }
        const int fd=open(tmp.c_str(),O_RDONLY|O_CLOEXEC|O_NOFOLLOW);
        if (fd<0) throw std::runtime_error("Cannot sync audio route recovery journal");
        const int result=fsync(fd); close(fd);
        if (result<0) throw std::runtime_error("Cannot sync audio route recovery journal");
        std::filesystem::rename(tmp,config.dataDir/"routes");
    }
    // WirePlumber's routes are restored once its metadata is there; without WirePlumber only the
    // player volumes are.
    void recover(bool wireplumber) {
        if (recovered || (wireplumber && !metadata)) return;
        if (!config.dataDir.empty()) {
            std::ifstream in(config.dataDir/"routes"); uint32_t oldCookie{};
            if (in >> oldCookie && oldCookie==cookie) {
                std::string serial,target,type,original; bool has{};
                unsigned count=0;
                std::map<uint32_t,std::string> restoring;
                std::map<uint32_t,VolumeLimits> restoringVolumes;
                std::string line; std::getline(in,line);
                while (++count<=256 && std::getline(in,line)) {
                    std::istringstream record(line);
                    if (!(record >> std::quoted(serial) >> std::quoted(target) >> has >> std::quoted(type) >> std::quoted(original))) continue;
                    bool hasVolume=false; VolumeLimits volume;
                    const bool restoreLimits=(record >> hasVolume >> volume.min >> volume.max) && hasVolume && volume.valid();
                    for (const auto& [id,node]:nodes) {
                        if (node->props[PW_KEY_OBJECT_SERIAL]!=serial) continue;
                        if (restoreLimits && !node->limits) return; // Await initial bound parameters.
                        if (restoreLimits && node->limits==unity) {
                            if (!setLimits(*node,volume)) throw std::runtime_error("Player volume recovery denied");
                            restoringVolumes.emplace(id,volume);
                        }
                        const auto current=targets.find(id);
                        // A user's later route always wins. A different server cookie or
                        // object serial cannot inherit a previous stream's restoration.
                        if (metadata && current!=targets.end() && current->second && current->second->text==target) {
                            if (pw_metadata_set_property(metadata,id,"target.object",has ? type.c_str() : nullptr,has ? original.c_str() : nullptr)<0)
                                throw std::runtime_error("Audio route recovery denied");
                            if (!has || original!=target) restoring.emplace(id,target);
                        }
                    }
                }
                // Metadata is implemented by WirePlumber, a different client.
                // A core sync does not acknowledge its property notification.
                // Wait before taking a new snapshot, or the dead sink becomes
                // the next instance's alleged original route.
                timespec deadline{}; pw_thread_loop_get_time(loop,&deadline,1000000000);
                const auto pending=[&] {
                    return std::any_of(restoringVolumes.begin(),restoringVolumes.end(),[&](const auto& entry) {
                        const auto node=nodes.find(entry.first);
                        return node!=nodes.end() && node->second->limits!=entry.second;
                    }) || std::any_of(restoring.begin(),restoring.end(),[&](const auto& entry) {
                        const auto it=targets.find(entry.first);
                        return it!=targets.end() && it->second && it->second->text==entry.second;
                    });
                };
                while (!failed && pending())
                    if (pw_thread_loop_timed_wait_full(loop,&deadline)<0) break;
                if (failed || pending()) throw std::runtime_error("Audio route recovery timed out");
            }
        }
        recovered=true;
        journal();
    }
    void waitRestored() {
        if (failed || !capture) return;
        const auto sink=pw_stream_get_node_id(capture);
        timespec deadline{}; pw_thread_loop_get_time(loop,&deadline,1000000000);
        // A core sync only acknowledges metadata writes. The policy manager must
        // finish relinking before removal, or it can send an unsolicited MPRIS Pause.
        auto attached=[&] {
            return std::any_of(links.begin(),links.end(),[&](const auto& link){return link.second.second==sink;});
        };
        while (!failed && attached())
            if (pw_thread_loop_timed_wait_full(loop,&deadline)<0) break;
    }
    // Native routes: the player volume back, then the links gone, which leaves the stream as it
    // was before (unlinked, or on whatever else links it).
    void restoreNative() {
        if (native.empty()) return;
        for (const auto& [id,route]:native) {
            const auto node=nodes.find(id);
            if (route->volume && node!=nodes.end() && node->second->props[PW_KEY_OBJECT_SERIAL]==route->serial &&
                node->second->limits==unity) setLimits(*node->second,*route->volume);
        }
        native.clear();
    }
    void restore() {
        routeReady.store(false);
        if (failed) return;
        restoreNative();
        if (!metadata) return;
        for (const auto& [id,route]:routes) restoreVolume(id,route);
        // Observe the restored source volume before reconnecting desktop audio.
        timespec deadline{}; pw_thread_loop_get_time(loop,&deadline,1000000000);
        const auto pending=[&] {
            return std::any_of(routes.begin(),routes.end(),[&](const auto& entry) {
                const auto node=nodes.find(entry.first); const auto& route=entry.second;
                return route.volume && *route.volume!=unity && node!=nodes.end() &&
                    node->second->props[PW_KEY_OBJECT_SERIAL]==route.serial && node->second->limits==unity;
            });
        };
        while (!failed && pending()) if (pw_thread_loop_timed_wait_full(loop,&deadline)<0) break;
        for (auto& [id,route]:routes) {
            const auto node=nodes.find(id);
            if (route.abandoned || node==nodes.end() || node->second->props[PW_KEY_OBJECT_SERIAL]!=route.serial) continue;
            const auto target=targets.find(id);
            if (target==targets.end() || !target->second || target->second->text!=route.target) continue;
            pw_metadata_set_property(metadata,id,"target.object",route.original ? route.original->type.c_str() : nullptr,
                route.original ? route.original->text.c_str() : nullptr);
        }
    }
    // WirePlumber's restore-stream remembers the last target.object per
    // application, so after our first takeover it sends every new stream of
    // that application
    // straight to this private sink, and even names it as that stream's
    // "original" route. Recognise both spellings of the sink, and any earlier
    // instance's sink name, which no longer exists.
    bool ours(const std::optional<Value>& value, const std::string& serial) const {
        return value && (value->text==serial || value->text==sinkName || value->text.starts_with("deezer-radio.silent."));
    }
    // Write target.object again with the other spelling of the same sink
    // (object serial <-> node name). The value changes, so the metadata always
    // notifies, WirePlumber always relinks, and the stream never falls back to
    // the desktop sink in between.
    void reassert(uint32_t id, Route& route, const std::string& serial, uint64_t now) {
        route.target = route.target==serial ? sinkName : serial;
        route.confirmed=false; route.requested=now; route.unlinkedSince=0; ++route.reasserted;
        journal(); // Persist the spelling we own before changing it.
        if (pw_metadata_set_property(metadata,id,"target.object",route.target==serial ? "Spa:Id" : nullptr,route.target.c_str())<0)
            throw std::runtime_error("PipeWire denied player routing");
    }
    uint32_t processOf(std::map<std::string,std::string>& p) const {
        // Keep per-stream identity for bridges such as PulseAudio.
        if (const auto at=p.find(PW_KEY_APP_PROCESS_ID); at!=p.end()) return integer(at->second);
        if (const auto at=clients.find(integer(p[PW_KEY_CLIENT_ID])); at!=clients.end()) return at->second->pid;
        return 0;
    }
    pw_proxy *link(uint32_t outNode, uint32_t outPort, uint32_t inNode, uint32_t inPort) {
        const auto text=[](uint32_t v){return std::to_string(v);};
        auto *props=pw_properties_new(PW_KEY_LINK_OUTPUT_NODE,text(outNode).c_str(),PW_KEY_LINK_OUTPUT_PORT,text(outPort).c_str(),
            PW_KEY_LINK_INPUT_NODE,text(inNode).c_str(),PW_KEY_LINK_INPUT_PORT,text(inPort).c_str(),
            PW_KEY_OBJECT_LINGER,"false",nullptr);
        if (!props) return nullptr;
        auto *proxy=static_cast<pw_proxy*>(pw_core_create_object(core,"link-factory",PW_TYPE_INTERFACE_Link,PW_VERSION_LINK,&props->dict,0));
        pw_properties_free(props);
        return proxy;
    }
    // A stream gets its ports from its session manager. Without one the radio asks for stereo
    // per-channel ports, as WirePlumber would; the stream converts from its own channel layout.
    static const spa_pod *portConfig(spa_pod_builder& b, bool output) {
        spa_audio_info_raw info{}; info.format=SPA_AUDIO_FORMAT_F32P; info.rate=rate; info.channels=2;
        info.position[0]=SPA_AUDIO_CHANNEL_FL; info.position[1]=SPA_AUDIO_CHANNEL_FR;
        spa_pod_frame frame;
        spa_pod_builder_push_object(&b,&frame,SPA_TYPE_OBJECT_ParamPortConfig,SPA_PARAM_PortConfig);
        spa_pod_builder_add(&b,
            SPA_PARAM_PORT_CONFIG_direction,SPA_POD_Id(output ? SPA_DIRECTION_OUTPUT : SPA_DIRECTION_INPUT),
            SPA_PARAM_PORT_CONFIG_mode,SPA_POD_Id(SPA_PARAM_PORT_CONFIG_MODE_dsp),0);
        spa_pod_builder_prop(&b,SPA_PARAM_PORT_CONFIG_format,0);
        spa_format_audio_raw_build(&b,SPA_PARAM_Format,&info);
        return static_cast<const spa_pod*>(spa_pod_builder_pop(&b,&frame));
    }
    static bool configurePorts(Node& node, bool output) {
        uint8_t bytes[1024]; spa_pod_builder b=SPA_POD_BUILDER_INIT(bytes,sizeof bytes);
        const auto *param=portConfig(b,output);
        return param && pw_node_set_param(node.proxy,SPA_PARAM_PortConfig,0,param)>=0;
    }
    bool hasPorts(uint32_t node, bool output) const {
        return std::any_of(ports.begin(),ports.end(),[&](const auto& p){return p.second.node==node && p.second.output==output;});
    }
    // Links each sink input to the player output of the same channel. A mono player feeds both.
    bool linkPorts(uint32_t playerId, uint32_t sinkId, NativeRoute& route) {
        std::vector<std::pair<uint32_t,const Port*>> outs, ins;
        for (const auto& [id,port]:ports) {
            if (port.node==playerId && port.output) outs.emplace_back(id,&port);
            if (port.node==sinkId && !port.output) ins.emplace_back(id,&port);
        }
        if (outs.empty() || ins.empty()) return false;
        for (const auto& [inId,in]:ins) {
            auto from=std::find_if(outs.begin(),outs.end(),[&](const auto& o){return o.second->channel==in->channel;});
            if (from==outs.end() && outs.size()==1) from=outs.begin();
            if (from==outs.end()) continue;
            auto *proxy=link(playerId,from->first,sinkId,inId);
            if (!proxy) throw std::runtime_error("PipeWire denied player routing");
            route.links.push_back(proxy);
        }
        return !route.links.empty();
    }
    AudioStats serviceNative(uint64_t now, AudioStats stats) {
        const auto sinkId=pw_stream_get_node_id(capture);
        const auto sink=nodes.find(sinkId);
        if (sink==nodes.end()) return stats;
        if (!sinkConfigured && !hasPorts(sinkId,false)) {
            // The radio's own node, configured through its stream: a registry binding of a node
            // this client exports never becomes usable.
            uint8_t bytes[1024]; spa_pod_builder b=SPA_POD_BUILDER_INIT(bytes,sizeof bytes);
            const auto *param=portConfig(b,false);
            if (!param || pw_stream_set_param(capture,SPA_PARAM_PortConfig,param)<0)
                throw std::runtime_error("PipeWire denied the radio's sink ports");
            sinkConfigured=true;
        }
        bool verified=true;
        for (auto& [id,node]:nodes) {
            auto& p=node->props;
            if (p[PW_KEY_MEDIA_CLASS]!="Stream/Output/Audio") continue;
            if (!instanceMatches.contains(id)) continue;
            auto it=native.find(id);
            if (it==native.end()) {
                auto route=std::make_unique<NativeRoute>();
                route->serial=p[PW_KEY_OBJECT_SERIAL]; route->requested=now;
                it=native.emplace(id,std::move(route)).first;
            }
            auto& route=*it->second;
            if (!hasPorts(id,true) && (!route.configured || now-route.requested>500000000ull)) {
                route.requested=now;
                if (!configurePorts(*node,true)) throw std::runtime_error("PipeWire denied player routing");
                route.configured=true;
            }
            bool linked=false, other=false;
            for (const auto& [linkId,pair]:links) {
                (void)linkId;
                if (pair.first==id) { linked |= pair.second==sinkId; other |= pair.second!=sinkId; }
            }
            // Watchdog: a player that reopens its ports, or a link refused, is linked again.
            if (!linked && (route.links.empty() || now-route.requested>2000000000ull)) {
                for (auto *old:route.links) pw_proxy_destroy(old);
                route.links.clear(); route.requested=now;
                if (linkPorts(id,sinkId,route)) ++route.remade;
            }
            if (route.remade>1) stats.reasserted+=route.remade-1;
            // Something else (a patchbay, another session manager) also plays it on the desktop:
            // the radio never removes links it didn't make, so it waits instead of doubling it.
            if (other) stats.status="Player is also linked elsewhere; waiting for exclusive routing";
            const bool exclusive=linked && !other;
            if (exclusive && node->limits) {
                if (!route.volume) {
                    route.volume=node->limits;
                    journal(); // Persist source-volume ownership before bypassing its slider.
                    if (!setLimits(*node,unity)) throw std::runtime_error("PipeWire denied player volume bypass");
                }
                if (node->limits==unity) route.volumeConfirmed=true;
            }
            verified &= exclusive && route.volumeConfirmed && node->limits==unity;
            ++stats.routed;
        }
        routeReady.store(verified && stats.routed>0);
        if (stats.routed && stats.status.starts_with("Waiting for the player"))
            stats.status=verified ? "Player audio routed (native PipeWire links, no WirePlumber)" : "Waiting for exclusive player routing";
        return stats;
    }
    AudioStats service(uint32_t pid) {
        LoopLock lock(loop);
        const auto now=monotonicNs();
        if (failed || streamError.load()) throw std::runtime_error(failure.empty() ? "PipeWire stream disconnected" : failure);
        AudioStats stats{captured.load(),rendered.load(),underruns.load(),overruns.load(),0,"Waiting for the player's audio"};
        // Bind once per player. Node IDs are invalidated on removal. Retry late
        // node properties at most four times a second, outside the audio callback.
        if (!playerIdentity.valid()) playerIdentity=flatpakIdentity(pid);
        if (now>=nextIdentityCheck && playerIdentity.valid()) {
            nextIdentityCheck=now+250000000ull;
            for (auto& [id,node]:nodes) {
                auto& p=node->props;
                if (instanceMatches.contains(id) || p[PW_KEY_MEDIA_CLASS]!="Stream/Output/Audio") continue;
                if (p[PW_KEY_APP_NAME]!="Deezer" || p[PW_KEY_APP_PROCESS_BINARY]!="deezer-desktop") continue;
                if (sameDeezerInstance(processOf(p),playerIdentity)) instanceMatches.insert(id);
            }
        }
        const bool wireplumber=std::any_of(clients.begin(),clients.end(),[](const auto& c){return c.second->wireplumber;});
        if (!wireplumber) {
            recover(false);
            if (!recovered) { stats.status="Waiting for player volume recovery"; return stats; }
            return serviceNative(now,stats);
        }
        if (!native.empty()) {
            // WirePlumber has started: hand the player over to it.
            routeReady.store(false); restoreNative(); journal();
        }
        if (!metadata) { stats.status="Waiting for WirePlumber default metadata"; return stats; }
        recover(true);
        if (!recovered) { stats.status="Waiting for player volume recovery"; return stats; }
        const auto sinkId=pw_stream_get_node_id(capture);
        const auto sink=nodes.find(sinkId);
        if (sink==nodes.end() || sink->second->props[PW_KEY_OBJECT_SERIAL].empty()) return stats;
        const auto sinkSerial=sink->second->props[PW_KEY_OBJECT_SERIAL];
        bool verified=true, manual=false;
        for (auto& [id,node]:nodes) {
            auto& p=node->props;
            if (p[PW_KEY_MEDIA_CLASS]!="Stream/Output/Audio") continue;
            const bool selected=instanceMatches.contains(id);
            if (!selected) {
                // Another app that WirePlumber restored into the
                // private sink: send it back to its desktop route, once.
                const auto target=targets.find(id);
                if (!routes.contains(id) && target!=targets.end() && ours(target->second,sinkSerial) && evicted.insert(id).second)
                    pw_metadata_set_property(metadata,id,"target.object",nullptr,nullptr);
                continue;
            }
            auto it=routes.find(id);
            if (it==routes.end()) {
                if (p["node.dont-move"]=="true" || p["node.dont-fallback"]=="true") {
                    stats.status="Player stream forbids safe routing"; verified=false; continue;
                }
                const auto before=targets[id];
                Route route; route.serial=p[PW_KEY_OBJECT_SERIAL]; route.target=sinkSerial; route.requested=now;
                // Never record this sink as the route to restore at shutdown.
                route.original=ours(before,sinkSerial) ? std::nullopt : before;
                // Already restored onto this sink: writing the same value sends no
                // notification, so the route would otherwise never be confirmed.
                if (before && (before->text==sinkSerial || before->text==sinkName)) { route.target=before->text; route.confirmed=true; }
                it=routes.emplace(id,std::move(route)).first;
                journal(); // Persist ownership before changing any desktop route.
                if (!it->second.confirmed && pw_metadata_set_property(metadata,id,"target.object","Spa:Id",sinkSerial.c_str())<0)
                    throw std::runtime_error("PipeWire denied player routing");
            }
            if (it->second.abandoned) { manual=true; continue; }
            bool linked=false, other=false;
            for (const auto& [linkId,pair]:links) {
                (void)linkId;
                if (pair.first==id) { linked |= pair.second==sinkId; other |= pair.second!=sinkId; }
            }
            auto& route=it->second;
            // Routing watchdog. A notification can be missed or coalesced, and
            // WirePlumber can leave a confirmed stream unlinked (for example when
            // the player reopens its stream on resume). Keep the route active.
            if (!route.confirmed) {
                const auto target=targets.find(id);
                if (target!=targets.end() && target->second && target->second->text==route.target) route.confirmed=true;
                else if (now-route.requested>1000000000ull) reassert(id,route,sinkSerial,now);
            } else if (!linked) {
                if (!route.unlinkedSince) route.unlinkedSince=now;
                else if (now-route.unlinkedSince>2000000000ull) reassert(id,route,sinkSerial,now);
            } else route.unlinkedSince=0;
            if (route.reasserted) stats.reasserted+=route.reasserted;
            const bool exclusive=route.confirmed && linked && !other;
            if (exclusive && node->limits) {
                if (!route.volume) {
                    route.volume=node->limits;
                    journal(); // Persist source-volume ownership before bypassing its slider.
                    if (!setLimits(*node,unity)) throw std::runtime_error("PipeWire denied player volume bypass");
                } else if (route.volumeConfirmed && node->limits!=unity) {
                    route.abandoned=true; manual=true;
                }
                if (node->limits==unity) route.volumeConfirmed=true;
            }
            // Clamp only effective gain. The player retains its own slider value,
            // including zero, and desktop playback regains it on restoration.
            verified &= exclusive && route.volumeConfirmed && node->limits==unity;
            ++stats.routed;
        }
        routeReady.store(verified && stats.routed>0 && !manual);
        if (manual) stats.status="Manual audio route detected; radio capture suspended until restart";
        else if (stats.routed) stats.status=verified ? "Player audio routed" : "Waiting for exclusive player routing";
        return stats;
    }
};
PipeWireAudio::PipeWireAudio(const AudioConfig& config, sr_output output, const std::atomic<bool> *mute, const std::atomic<bool> *paused) : impl_(std::make_unique<Impl>(config,output,mute,paused)) { impl_->start(); }
PipeWireAudio::~PipeWireAudio()=default;
void PipeWireAudio::update(MixState state) {
    // At most one publication per 20 ms worker cycle. If output is suspended,
    // retain silence rather than blocking the desktop worker.
    impl_->states.push(state);
    impl_->hardMute.store(state.hardMute,std::memory_order_relaxed);
}
AudioStats PipeWireAudio::service(uint32_t pid) { return impl_->service(pid); }
bool deezerFlatpak(uint32_t pid) { return flatpakIdentity(pid).valid(); }
}
