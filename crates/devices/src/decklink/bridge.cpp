#ifdef _WIN32
#include <objbase.h>
#include <oleauto.h>
#include <DeckLinkAPI.h>
#include <DeckLinkAPI_i.c>
#define DECKLINK_CALL STDMETHODCALLTYPE
#else
#include <DeckLinkAPIVideoOutput_v14_2_1.h>
#include <dlfcn.h>
#define DECKLINK_CALL
#endif

#include <array>
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <optional>
#include <set>
#include <string>

namespace {
constexpr int width = 1920;
constexpr int height = 1080;
constexpr int stride = width * 2;
constexpr int sample_rate = 48000;
constexpr unsigned preroll = 4;
constexpr unsigned pool_size = 12;

template<class T> struct Release {
    void operator()(T* ptr) const { if (ptr) ptr->Release(); }
};
template<class T> using Com = std::unique_ptr<T, Release<T>>;

template<class T, class U> Com<T> query(U& object, REFIID iid)
{
    void* ptr = nullptr;
    if (object.QueryInterface(iid, &ptr) != S_OK) return {};
    return Com<T>(static_cast<T*>(ptr));
}

#ifdef _WIN32
class Runtime {
public:
    const char* open(const char*)
    {
        const auto result = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        initialized = SUCCEEDED(result);
        return (initialized || result == RPC_E_CHANGED_MODE) ? nullptr : "initializing COM";
    }

    ~Runtime() { if (initialized) CoUninitialize(); }

    Com<IDeckLinkIterator> iterator() const
    {
        void* ptr = nullptr;
        if (CoCreateInstance(CLSID_CDeckLinkIterator, nullptr, CLSCTX_ALL,
                             IID_IDeckLinkIterator, &ptr) != S_OK) return {};
        return Com<IDeckLinkIterator>(static_cast<IDeckLinkIterator*>(ptr));
    }

private:
    bool initialized = false;
};
#else
struct CloseLibrary {
    void operator()(void* ptr) const { dlclose(ptr); }
};
using Library = std::unique_ptr<void, CloseLibrary>;

class Runtime {
public:
    const char* open(const char* override_path)
    {
#ifdef __APPLE__
        constexpr const char* path = "/Library/Frameworks/DeckLinkAPI.framework/DeckLinkAPI";
#else
        constexpr const char* path = "libDeckLinkAPI.so";
#endif
        library.reset(dlopen(override_path ? override_path : path, RTLD_LOCAL | RTLD_NOW));
        return library ? nullptr : dlerror();
    }

    Com<IDeckLinkIterator> iterator() const
    {
        using Factory = IDeckLinkIterator* (*)();
        const auto symbol = dlsym(library.get(), "CreateDeckLinkIteratorInstance_0004");
        return Com<IDeckLinkIterator>(symbol ? reinterpret_cast<Factory>(symbol)() : nullptr);
    }

private:
    Library library;
};
#endif

std::string display_name(IDeckLink& device)
{
#ifdef _WIN32
    BSTR raw = nullptr;
    if (device.GetDisplayName(&raw) != S_OK || !raw) return {};
    const std::unique_ptr<OLECHAR, decltype(&SysFreeString)> name(raw, SysFreeString);
    const auto length = static_cast<int>(SysStringLen(raw));
    const auto size = WideCharToMultiByte(CP_UTF8, 0, raw, length, nullptr, 0, nullptr, nullptr);
    if (!size) return {};
    std::string utf8(static_cast<std::size_t>(size), '\0');
    if (!WideCharToMultiByte(CP_UTF8, 0, raw, length, utf8.data(), size, nullptr, nullptr))
        return {};
    return utf8;
#elif defined(__APPLE__)
    CFStringRef name = nullptr;
    if (device.GetDisplayName(&name) != S_OK || !name) return {};
    std::array<char, 1024> utf8{};
    const auto ok = CFStringGetCString(name, utf8.data(), utf8.size(), kCFStringEncodingUTF8);
    CFRelease(name);
    return ok ? utf8.data() : "";
#else
    const char* name = nullptr;
    if (device.GetDisplayName(&name) != S_OK || !name) return {};
    const auto free_name = [](const char* ptr) { std::free(const_cast<char*>(ptr)); };
    const std::unique_ptr<const char, decltype(free_name)> owned(name, free_name);
    return owned.get();
#endif
}

std::string device_id(IDeckLink& device, const std::string& name)
{
    const auto attributes = query<IDeckLinkProfileAttributes>(device, IID_IDeckLinkProfileAttributes);
    int64_t id = 0;
    if (attributes && attributes->GetInt(BMDDeckLinkPersistentID, &id) == S_OK)
        return "id:" + std::to_string(id);
    if (attributes && attributes->GetInt(BMDDeckLinkTopologicalID, &id) == S_OK)
        return "port:" + std::to_string(id);
    return name;
}

bool supports_mode(IDeckLinkOutput_v14_2_1& output, BMDDisplayMode mode)
{
    BMDDisplayMode actual{};
#ifdef _WIN32
    BOOL supported = FALSE;
#else
    bool supported = false;
#endif
    return output.DoesSupportVideoMode(bmdVideoConnectionSDI, mode, bmdFormat8BitYUV,
        bmdNoVideoOutputConversion, bmdSupportedVideoModeDefault, &actual, &supported) == S_OK
        && supported && actual == mode;
}

struct Slot {
    std::atomic<IDeckLinkVideoFrame_v14_2_1*> frame{nullptr};
    std::atomic<unsigned> in_flight{0};
};

class Callback final : public IDeckLinkVideoOutputCallback_v14_2_1 {
public:
    std::array<Slot, pool_size> slots{};
    std::atomic<unsigned> missed{0};
    std::atomic<uint64_t> completed{0};

    HRESULT DECKLINK_CALL QueryInterface(REFIID iid, void** out) override
    {
        if (!out) return E_POINTER;
        *out = nullptr;
#ifdef __APPLE__
        const auto unknown = CFUUIDGetUUIDBytes(IUnknownUUID);
#elif defined(_WIN32)
        const auto unknown = __uuidof(IUnknown);
#else
        const auto unknown = IID_IUnknown;
#endif
        if (std::memcmp(&iid, &unknown, sizeof(iid)) != 0 &&
            std::memcmp(&iid, &IID_IDeckLinkVideoOutputCallback_v14_2_1, sizeof(iid)) != 0)
            return E_NOINTERFACE;
        *out = static_cast<IDeckLinkVideoOutputCallback_v14_2_1*>(this);
        AddRef();
        return S_OK;
    }

    ULONG DECKLINK_CALL AddRef() override { return ++refs; }
    ULONG DECKLINK_CALL Release() override
    {
        const auto count = --refs;
        if (!count) delete this;
        return count;
    }

    HRESULT DECKLINK_CALL ScheduledFrameCompleted(IDeckLinkVideoFrame_v14_2_1* frame,
                                    BMDOutputFrameCompletionResult result) override
    {
        if (result == bmdOutputFrameDisplayedLate || result == bmdOutputFrameDropped) {
            ++missed;
        } else if (result == bmdOutputFrameCompleted) {
            missed = 0;
            ++completed;
        }
        for (auto& slot : slots) {
            if (slot.frame == frame) {
                --slot.in_flight;
                break;
            }
        }
        return S_OK;
    }

    HRESULT DECKLINK_CALL ScheduledPlaybackHasStopped() override { return S_OK; }

private:
    std::atomic<ULONG> refs{1};
};

std::mutex lease_mutex;
std::set<std::string> leases;

struct Playback {
    Runtime runtime;
    Com<Callback> callback;
    std::array<Com<IDeckLinkMutableVideoFrame_v14_2_1>, pool_size> frames;
    Com<IDeckLinkOutput_v14_2_1> output;
    std::string lease;
    bool video_enabled = false;
    bool audio_enabled = false;
    bool started = false;
    int64_t frame_duration;
    int64_t time_scale;
    std::optional<int64_t> first_video;
    std::optional<int64_t> first_audio;

    ~Playback()
    {
        if (started) output->StopScheduledPlayback(0, nullptr, sample_rate);
        if (audio_enabled) output->DisableAudioOutput();
        if (video_enabled) output->DisableVideoOutput();
        if (callback) output->SetScheduledFrameCompletionCallback(nullptr);
        output.reset();
        frames = {};
        callback.reset();
        if (!lease.empty()) {
            const std::lock_guard<std::mutex> lock(lease_mutex);
            leases.erase(lease);
        }
    }

    const char* allocate_frame(unsigned slot)
    {
        IDeckLinkMutableVideoFrame_v14_2_1* frame = nullptr;
        if (output->CreateVideoFrame(width, height, stride, bmdFormat8BitYUV,
                                     bmdFrameFlagDefault, &frame) != S_OK || !frame)
            return "allocating a video frame";
        frames[slot].reset(frame);
        callback->slots[slot].frame = frame;
        return nullptr;
    }

    const char* start_if_ready()
    {
        if (started) return nullptr;
        uint32_t video = 0;
        uint32_t audio = 0;
        if (output->GetBufferedVideoFrameCount(&video) != S_OK ||
            output->GetBufferedAudioSampleFrameCount(&audio) != S_OK)
            return "querying preroll buffers";
        if (!first_video || !first_audio || video < preroll ||
            audio * time_scale < (preroll - 1) * frame_duration * sample_rate) return nullptr;
        if (output->EndAudioPreroll() != S_OK) return "ending audio preroll";
        const auto start = *first_video < *first_audio ? *first_video : *first_audio;
        if (output->StartScheduledPlayback(start, time_scale, 1.0) != S_OK)
            return "starting scheduled playback";
        started = true;
        return nullptr;
    }
};
}

extern "C" const char* ff_decklink_devices(const char* path, void* context,
                                          const uint32_t* modes, unsigned count,
                                          void (*device)(void*, const char*, const char*, uint32_t))
try {
    Runtime runtime;
    if (const auto* error = runtime.open(path)) return error;
    auto devices = runtime.iterator();
    if (!devices) return "DeckLink device iterator unavailable; check the Desktop Video driver";
    IDeckLink* raw = nullptr;
    while (devices->Next(&raw) == S_OK && raw) {
        const Com<IDeckLink> card(raw);
        const auto output = query<IDeckLinkOutput_v14_2_1>(*card, IID_IDeckLinkOutput_v14_2_1);
        if (!output) continue;
        uint32_t supported = 0;
        for (unsigned index = 0; index < count; ++index)
            if (supports_mode(*output, static_cast<BMDDisplayMode>(modes[index])))
                supported |= uint32_t{1} << index;
        const auto name = display_name(*card);
        const auto id = device_id(*card, name);
        if (!id.empty()) device(context, id.c_str(), name.c_str(), supported);
    }
    return nullptr;
} catch (...) {
    return "enumerating DeckLink devices";
}

extern "C" const char* ff_decklink_open(const char* path, const char* identifier, uint32_t mode_id,
                                          int64_t frame_duration, int64_t time_scale, void** handle)
try {
    auto playback = std::make_unique<Playback>();
    const auto mode = static_cast<BMDDisplayMode>(mode_id);
    playback->frame_duration = frame_duration;
    playback->time_scale = time_scale;
    if (const auto* error = playback->runtime.open(path)) return error;
    auto devices = playback->runtime.iterator();
    if (!devices) return "DeckLink device iterator unavailable; check the Desktop Video driver";

    Com<IDeckLink> selected;
    std::string id;
    IDeckLink* raw = nullptr;
    while (devices->Next(&raw) == S_OK && raw) {
        Com<IDeckLink> card(raw);
        const auto name = display_name(*card);
        const auto candidate = device_id(*card, name);
        if (candidate != identifier && name != identifier) continue;
        if (selected) return "device selection is ambiguous; use its hardware ID";
        id = candidate;
        selected = std::move(card);
    }
    if (!selected) return "device not found";
    {
        const std::lock_guard<std::mutex> lock(lease_mutex);
        if (!leases.insert(id).second) return "device is already in use";
        playback->lease = std::move(id);
    }

    playback->output = query<IDeckLinkOutput_v14_2_1>(*selected, IID_IDeckLinkOutput_v14_2_1);
    auto& output = playback->output;
    if (!output || !supports_mode(*output, mode)) return "device does not support the configured progressive 1080 SDI mode";
    const auto config = query<IDeckLinkConfiguration>(*selected, IID_IDeckLinkConfiguration);
    int64_t connection = 0;
    if (!config ||
        ((config->GetInt(bmdDeckLinkConfigVideoOutputConnection, &connection) != S_OK ||
          connection != bmdVideoConnectionSDI) &&
         config->SetInt(bmdDeckLinkConfigVideoOutputConnection, bmdVideoConnectionSDI) != S_OK))
        return "selecting the SDI output connection";

    if (output->EnableVideoOutput(mode, bmdVideoOutputFlagDefault) != S_OK)
        return "enabling progressive 1080 video";
    playback->video_enabled = true;
    if (output->EnableAudioOutput(bmdAudioSampleRate48kHz, bmdAudioSampleType16bitInteger, 2,
                                  bmdAudioOutputStreamTimestamped) != S_OK)
        return "enabling embedded stereo PCM";
    playback->audio_enabled = true;

    playback->callback.reset(new Callback());
    for (unsigned slot = 0; slot < preroll; ++slot) {
        if (const auto* error = playback->allocate_frame(slot)) return error;
    }
    if (output->SetScheduledFrameCompletionCallback(playback->callback.get()) != S_OK)
        return "registering the video completion callback";
    if (output->BeginAudioPreroll() != S_OK) return "beginning audio preroll";

    *handle = playback.release();
    return nullptr;
} catch (...) {
    return "opening the DeckLink device";
}

extern "C" void ff_decklink_close(void* handle)
{
    delete static_cast<Playback*>(handle);
}

extern "C" int ff_decklink_clock(void* handle, int64_t* time)
{
    auto& playback = *static_cast<Playback*>(handle);
    if (!playback.started) return 0;
    double speed = 0;
    return playback.output->GetScheduledStreamTime(playback.time_scale, time, &speed) == S_OK ? 1 : -1;
}

extern "C" const char* ff_decklink_buffer(void* handle, unsigned* index, void** bytes,
                                           bool* running)
{
    auto& playback = *static_cast<Playback*>(handle);
    *running = playback.started;
    *bytes = nullptr;
    if (playback.callback->missed >= 3)
        return "hardware reported consecutive late or dropped frames";
    for (unsigned slot = 0; slot < pool_size; ++slot) {
        if (playback.callback->slots[slot].in_flight) continue;
        *index = slot;
        if (!playback.frames[slot]) {
            if (const auto* error = playback.allocate_frame(slot)) return error;
        }
        if (playback.frames[slot]->GetBytes(bytes) != S_OK || !*bytes)
            return "accessing the video buffer";
        return nullptr;
    }
    return nullptr;
}

extern "C" const char* ff_decklink_video(void* handle, unsigned index, int64_t pts, unsigned count)
{
    auto& playback = *static_cast<Playback*>(handle);
    auto& slot = playback.callback->slots[index];
    for (unsigned frame = 0; frame < count; ++frame) {
        ++slot.in_flight;
        const auto time = pts + frame * playback.frame_duration;
        if (playback.output->ScheduleVideoFrame(playback.frames[index].get(), time,
                                                playback.frame_duration, playback.time_scale) != S_OK) {
            --slot.in_flight;
            return "scheduling video";
        }
    }
    if (!playback.first_video) playback.first_video = pts;
    return playback.start_if_ready();
}

extern "C" const char* ff_decklink_audio(void* handle, int16_t* pcm, uint32_t count,
                                        int64_t pts, uint32_t* written, bool* running)
{
    auto& playback = *static_cast<Playback*>(handle);
    if (playback.output->ScheduleAudioSamples(pcm, count, pts, sample_rate, written) != S_OK)
        return "scheduling audio";
    if (*written && !playback.first_audio) playback.first_audio = pts * (playback.time_scale / sample_rate);
    const auto* error = playback.start_if_ready();
    *running = playback.started;
    return error;
}

extern "C" uint64_t ff_decklink_completed(void* handle)
{
    return static_cast<Playback*>(handle)->callback->completed.load();
}

namespace {
using CaptureFrame = void (*)(void*, int, int64_t, const void*, int, int);

class InputCallback final : public IDeckLinkInputCallback {
public:
    InputCallback(void* context, CaptureFrame frame) : context(context), frame(frame) {}

    HRESULT DECKLINK_CALL QueryInterface(REFIID iid, void** out) override
    {
        if (!out) return E_POINTER;
        *out = nullptr;
#ifdef __APPLE__
        const auto unknown = CFUUIDGetUUIDBytes(IUnknownUUID);
#elif defined(_WIN32)
        const auto unknown = __uuidof(IUnknown);
#else
        const auto unknown = IID_IUnknown;
#endif
        if (std::memcmp(&iid, &unknown, sizeof(iid)) != 0 &&
            std::memcmp(&iid, &IID_IDeckLinkInputCallback, sizeof(iid)) != 0)
            return E_NOINTERFACE;
        *out = static_cast<IDeckLinkInputCallback*>(this);
        AddRef();
        return S_OK;
    }

    ULONG DECKLINK_CALL AddRef() override { return ++refs; }
    ULONG DECKLINK_CALL Release() override
    {
        const auto count = --refs;
        if (!count) delete this;
        return count;
    }

    HRESULT DECKLINK_CALL VideoInputFormatChanged(BMDVideoInputFormatChangedEvents,
                                          IDeckLinkDisplayMode*, BMDDetectedVideoInputFormatFlags) override
    {
        return S_OK;
    }

    HRESULT DECKLINK_CALL VideoInputFrameArrived(IDeckLinkVideoInputFrame* video,
                                         IDeckLinkAudioInputPacket* audio) override
    {
        const std::lock_guard<std::mutex> lock(callback_mutex);
        if (!context) return S_OK;
        if (video && (video->GetFlags() & bmdFrameHasNoInputSource)) return S_OK;
        if (video && video->GetWidth() == width && video->GetHeight() == height &&
            video->GetPixelFormat() == bmdFormat8BitYUV) {
            const auto buffer = query<IDeckLinkVideoBuffer>(*video, IID_IDeckLinkVideoBuffer);
            if (buffer && buffer->StartAccess(bmdBufferAccessRead) == S_OK) {
                BMDTimeValue pts = 0, duration = 0;
                void* data = nullptr;
                const auto row = video->GetRowBytes();
                uint64_t size = 0;
                if (row >= stride && row <= stride * 2 &&
                    buffer->GetSize(&size) == S_OK && size >= static_cast<uint64_t>(row) * height &&
                    video->GetStreamTime(&pts, &duration, 1000000) == S_OK &&
                    buffer->GetBytes(&data) == S_OK && data)
                    frame(context, 0, pts, data, static_cast<int>(row), height);
                buffer->EndAccess(bmdBufferAccessRead);
            }
        }
        if (audio) {
            BMDTimeValue pts = 0;
            void* data = nullptr;
            const auto samples = audio->GetSampleFrameCount();
            if (samples > 0 && samples <= sample_rate &&
                audio->GetPacketTime(&pts, 1000000) == S_OK &&
                audio->GetBytes(&data) == S_OK && data)
                frame(context, 1, pts, data, static_cast<int>(samples), 0);
        }
        return S_OK;
    }

    void detach()
    {
        const std::lock_guard<std::mutex> lock(callback_mutex);
        context = nullptr;
    }

private:
    std::mutex callback_mutex;
    void* context;
    CaptureFrame frame;
    std::atomic<ULONG> refs{1};
};

std::set<std::string> input_leases;

struct Capture {
    Runtime runtime;
    Com<InputCallback> callback;
    Com<IDeckLinkInput> input;
    std::string lease;
    bool video = false;
    bool audio = false;
    bool started = false;

    ~Capture()
    {
        if (callback) callback->detach();
        if (input) {
            if (started) input->StopStreams();
            input->SetCallback(nullptr);
            if (audio) input->DisableAudioInput();
            if (video) input->DisableVideoInput();
            input.reset();
        }
        if (!lease.empty()) {
            const std::lock_guard<std::mutex> lock(lease_mutex);
            input_leases.erase(lease);
        }
    }
};
}

extern "C" const char* ff_decklink_capture_open(const char* path, const char* identifier,
    uint32_t mode_id, void* context, CaptureFrame frame, void** handle)
try {
    auto capture = std::make_unique<Capture>();
    if (const auto* error = capture->runtime.open(path)) return error;
    auto devices = capture->runtime.iterator();
    if (!devices) return "DeckLink device iterator unavailable; check the Desktop Video driver";
    IDeckLink* raw = nullptr;
    Com<IDeckLink> selected;
    std::string id;
    while (devices->Next(&raw) == S_OK && raw) {
        Com<IDeckLink> device(raw);
        const auto name = display_name(*device);
        const auto candidate = device_id(*device, name);
        if (candidate != identifier && name != identifier) continue;
        if (selected) return "device selection is ambiguous; use its hardware ID";
        id = candidate;
        selected = std::move(device);
    }
    if (!selected) return "device not found";
    {
        const std::lock_guard<std::mutex> lock(lease_mutex);
        if (!input_leases.insert(id).second) return "device input is already in use";
        capture->lease = std::move(id);
    }
    capture->input = query<IDeckLinkInput>(*selected, IID_IDeckLinkInput);
    if (!capture->input) return "device does not support capture";
    const auto config = query<IDeckLinkConfiguration>(*selected, IID_IDeckLinkConfiguration);
    if (!config) return "device input configuration is unavailable";
    int64_t connection = 0;
    if ((config->GetInt(bmdDeckLinkConfigVideoInputConnection, &connection) != S_OK ||
         connection != bmdVideoConnectionSDI) &&
        config->SetInt(bmdDeckLinkConfigVideoInputConnection, bmdVideoConnectionSDI) != S_OK)
        return "selecting SDI input";
    if ((config->GetInt(bmdDeckLinkConfigAudioInputConnection, &connection) != S_OK ||
         connection != bmdAudioConnectionEmbedded) &&
        config->SetInt(bmdDeckLinkConfigAudioInputConnection, bmdAudioConnectionEmbedded) != S_OK)
        return "selecting embedded SDI audio";
    auto& input = capture->input;
    const auto mode = static_cast<BMDDisplayMode>(mode_id);
    if (input->EnableVideoInput(mode, bmdFormat8BitYUV, bmdVideoInputFlagDefault) != S_OK)
        return "enabling progressive 1080 SDI capture at the program frame rate";
    capture->video = true;
    if (input->EnableAudioInput(bmdAudioSampleRate48kHz, bmdAudioSampleType16bitInteger, 2) != S_OK)
        return "enabling 48 kHz stereo SDI capture";
    capture->audio = true;
    capture->callback.reset(new InputCallback(context, frame));
    if (input->SetCallback(capture->callback.get()) != S_OK) return "setting capture callback";
    if (input->StartStreams() != S_OK) return "starting capture streams";
    capture->started = true;
    *handle = capture.release();
    return nullptr;
} catch (...) {
    return "opening DeckLink input";
}

extern "C" void ff_decklink_capture_close(void* handle)
{
    delete static_cast<Capture*>(handle);
}

extern "C" const char* ff_decklink_capture_devices(const char* path, void* context,
    void (*device)(void*, const char*, const char*))
try {
    Runtime runtime;
    if (const auto* error = runtime.open(path)) return error;
    auto devices = runtime.iterator();
    if (!devices) return "DeckLink device iterator unavailable; check the Desktop Video driver";
    IDeckLink* raw = nullptr;
    while (devices->Next(&raw) == S_OK && raw) {
        const Com<IDeckLink> card(raw);
        if (!query<IDeckLinkInput>(*card, IID_IDeckLinkInput)) continue;
        const auto name = display_name(*card);
        const auto id = device_id(*card, name);
        if (!id.empty()) device(context, id.c_str(), name.c_str());
    }
    return nullptr;
} catch (...) {
    return "enumerating DeckLink capture devices";
}
