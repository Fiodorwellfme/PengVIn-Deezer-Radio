// SPDX-License-Identifier: GPL-3.0-or-later
#include "artwork.h"

#include <curl/curl.h>
#include <chrono>
#include <cstring>
#include <memory>
#include <string_view>

extern "C" [[gnu::visibility("hidden")]] bool deezer_decode_cover(const unsigned char*, size_t, unsigned char*, size_t);

namespace radio {
namespace {
struct Transfer {
    std::vector<unsigned char> bytes;
    const std::atomic<bool>& stop;
    const std::atomic<uint64_t>& generation;
    uint64_t expected;
};
size_t receive(char *data,size_t size,size_t count,void *context) noexcept {
    auto& t=*static_cast<Transfer*>(context);
    if (size && count>Artwork::maxBytes/size) return 0;
    const auto n=size*count;
    if (n>Artwork::maxBytes-t.bytes.size()) return 0;
    try { t.bytes.insert(t.bytes.end(),data,data+n); return n; } catch (...) { return 0; }
}
int cancelled(void *context) noexcept {
    const auto& t=*static_cast<Transfer*>(context);
    return t.stop.load() || t.generation.load()!=t.expected;
}
int progress(void *context,curl_off_t,curl_off_t,curl_off_t,curl_off_t) noexcept { return cancelled(context); }
std::atomic<deezer_fetch_fn> hostFetch{};
bool allowed(const std::string& url) {
    const auto u=std::unique_ptr<CURLU,decltype(&curl_url_cleanup)>(curl_url(),curl_url_cleanup);
    if (!u || curl_url_set(u.get(),CURLUPART_URL,url.c_str(),0)!=CURLUE_OK) return false;
    auto part=[&](CURLUPart p) {
        char *value=nullptr; std::string out;
        if (curl_url_get(u.get(),p,&value,0)==CURLUE_OK) { out=value; curl_free(value); }
        return out;
    };
    if (!part(CURLUPART_USER).empty() || !part(CURLUPART_PASSWORD).empty()) return false;
    const auto scheme=part(CURLUPART_SCHEME), host=part(CURLUPART_HOST);
    return scheme=="https" && (part(CURLUPART_PORT).empty() || part(CURLUPART_PORT)=="443") &&
        host=="cdn-images.dzcdn.net";
}
// Only compare identifiers for the known Deezer cover path. Other URLs
// must match literally, apart from fragments (never part of an HTTP request).
std::string_view identity(std::string_view url) {
    constexpr std::string_view prefix="https://cdn-images.dzcdn.net/images/cover/";
    url=url.substr(0,url.find('#'));
    if (url.starts_with(prefix)) {
        const auto id=url.substr(prefix.size(),32);
        if (id.size()==32 && id.find_first_not_of("0123456789abcdef")==id.npos &&
            url.substr(prefix.size()+32).starts_with("/")) return url.substr(0,prefix.size()+32);
    }
    return url;
}
bool image(const std::vector<unsigned char>& b) {
    const bool png=b.size()>=24 && !std::memcmp(b.data(),"\x89PNG\r\n\x1a\n",8);
    const bool jpeg=b.size()>=3 && b[0]==0xff && b[1]==0xd8 && b[2]==0xff;
    const bool webp=b.size()>=12 && !std::memcmp(b.data(),"RIFF",4) && !std::memcmp(b.data()+8,"WEBP",4);
    // The worker decodes with dimension and allocation limits before publishing.
    return png || jpeg || webp;
}
std::vector<unsigned char> fetch(const std::string& url,Transfer& t) {
    if (!allowed(url)) return {};
    if (url.starts_with("https:")) {
        // The game has no network under PengVIn: the host downloads, from a program allowed it.
        if (const auto host=hostFetch.load()) {
            std::vector<unsigned char> bytes(Artwork::maxBytes);
            const auto n=host(url.c_str(),bytes.data(),bytes.size(),cancelled,&t);
            if (n!=SIZE_MAX) {
                if (n==0 || n>bytes.size()) return {};
                bytes.resize(n);
                return image(bytes) ? bytes : std::vector<unsigned char>{};
            }
        }
    }
    auto curl=std::unique_ptr<CURL,decltype(&curl_easy_cleanup)>(curl_easy_init(),curl_easy_cleanup);
    if (!curl) return {};
    curl_easy_setopt(curl.get(),CURLOPT_URL,url.c_str());
    curl_easy_setopt(curl.get(),CURLOPT_PROTOCOLS_STR,"https");
    curl_easy_setopt(curl.get(),CURLOPT_FOLLOWLOCATION,0L);
    curl_easy_setopt(curl.get(),CURLOPT_NOSIGNAL,1L);
    curl_easy_setopt(curl.get(),CURLOPT_TIMEOUT_MS,1500L);
    curl_easy_setopt(curl.get(),CURLOPT_CONNECTTIMEOUT_MS,750L);
    curl_easy_setopt(curl.get(),CURLOPT_MAXFILESIZE_LARGE,curl_off_t(Artwork::maxBytes));
    curl_easy_setopt(curl.get(),CURLOPT_WRITEFUNCTION,receive);
    curl_easy_setopt(curl.get(),CURLOPT_WRITEDATA,&t);
    curl_easy_setopt(curl.get(),CURLOPT_XFERINFOFUNCTION,progress);
    curl_easy_setopt(curl.get(),CURLOPT_XFERINFODATA,&t);
    curl_easy_setopt(curl.get(),CURLOPT_NOPROGRESS,0L);
    if (curl_easy_perform(curl.get())!=CURLE_OK) return {};
    long status=0; curl_easy_getinfo(curl.get(),CURLINFO_RESPONSE_CODE,&status);
    if (status!=0 && status!=200) return {};
    return image(t.bytes) ? std::move(t.bytes) : std::vector<unsigned char>{};
}
}
bool artworkAllowed(const std::string& url) { return allowed(url); }
void setArtworkFetch(deezer_fetch_fn fetch) { hostFetch.store(fetch); }
Artwork::Artwork() {
    static std::once_flag initialized;
    std::call_once(initialized,[]{curl_global_init(CURL_GLOBAL_DEFAULT);});
    worker_=std::thread([this]{run();});
}
Artwork::~Artwork() { stop_.store(true); wake_.notify_all(); if(worker_.joinable())worker_.join(); }
void Artwork::request(const std::string& key,const std::string& url) {
    std::lock_guard lock(mutex_);
    // Different tracks on one album can share the same cover. Keep the
    // completed pixels and revision, including across MPRIS track IDs.
    if ((url_==url && key_==key) || (!bytes_.empty() && identity(url_)==identity(url))) {
        key_=key;
        return;
    }
    key_=key; url_=url; bytes_.clear(); ++revision_; ++generation_;
    pending_=!url.empty(); wake_.notify_all();
}
uint64_t Artwork::revision() { std::lock_guard lock(mutex_); return revision_; }
size_t Artwork::copy(uint64_t revision,unsigned char *out,size_t capacity) {
    std::lock_guard lock(mutex_);
    if (revision!=revision_) return 0;
    if (out && capacity>=bytes_.size()) std::memcpy(out,bytes_.data(),bytes_.size());
    return bytes_.size();
}
void Artwork::run() noexcept {
    try {

        while (!stop_.load()) {
            std::unique_lock lock(mutex_);
            wake_.wait(lock,[&]{return stop_.load() || pending_;});
            if (stop_.load()) return;
            const auto generation=generation_.load(); const auto url=url_; pending_=false;
            lock.unlock();
            Transfer transfer{{},stop_,generation_,generation};
            auto bytes=fetch(url,transfer);
            if (!image(bytes) || cancelled(&transfer)) continue;
            std::vector<unsigned char> rgba(256*256*4);
            if (!deezer_decode_cover(bytes.data(),bytes.size(),rgba.data(),rgba.size())) continue;
            lock.lock();
            if (generation==generation_.load() && !stop_.load()) { bytes_=std::move(rgba); ++revision_; }
        }
    } catch (...) { /* Failed artwork leaves the station logo; audio continues. */ }
}
}
