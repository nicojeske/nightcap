// wasrec: the audio half of Nightcap's e2e stand-in recorder on Windows. One Track per process.
//
//   wasrec loopback <pid> <out.wav>      process-tree loopback (include <pid> and its children)
//   wasrec rec <device|default> <out.wav>  a capture endpoint (the mic); <device> is part of its name
//
// Records 48 kHz stereo s16 until its stdin closes, then writes <out.wav> and <out.wav>.json: the QPC time
// (100 ns units, the clock Windows.Graphics.Capture stamps frames with) of the first sample. Packets carry
// their own QPC time; where one starts later than the samples so far reach, the gap is filled with silence,
// so the file's timeline is the clock's. From the Windows VM spike's wasprobe (spike/windows-vm).
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <initguid.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <functiondiscoverykeys_devpkey.h>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <string>
#include <thread>
#include <vector>

#define CHECK(x) do { HRESULT hr_ = (x); if (FAILED(hr_)) { fprintf(stderr, "%s failed: 0x%08lx (line %d)\n", #x, (unsigned long)hr_, __LINE__); exit(2); } } while (0)

// From audioclientactivationparams.h (not in mingw-w64).
enum ACT_TYPE { ACT_DEFAULT = 0, ACT_PROCESS_LOOPBACK = 1 };
enum PL_MODE { PL_INCLUDE_TREE = 0, PL_EXCLUDE_TREE = 1 };
struct ACT_PARAMS { ACT_TYPE type; DWORD targetPid; PL_MODE mode; };
DEFINE_GUID(IID_IAgileObject_, 0x94ea2b94, 0xe9cc, 0x49e0, 0xc0, 0xff, 0xee, 0x64, 0xca, 0x8f, 0x5b, 0x90);

static const uint32_t RATE = 48000;
static std::atomic<bool> stopping{false};

static WAVEFORMATEX fmt48k() {
  WAVEFORMATEX f{};
  f.wFormatTag = WAVE_FORMAT_PCM; f.nChannels = 2; f.nSamplesPerSec = RATE; f.wBitsPerSample = 16;
  f.nBlockAlign = 4; f.nAvgBytesPerSec = RATE * 4;
  return f;
}

static void writeWav(const char* path, const std::vector<int16_t>& s) {
  FILE* f = fopen(path, "wb");
  if (!f) { perror(path); exit(2); }
  uint32_t data = (uint32_t)(s.size() * 2), riff = 36 + data, fmtLen = 16, rate = RATE, bps = rate * 4;
  uint16_t pcm = 1, ch = 2, align = 4, bits = 16;
  fwrite("RIFF", 1, 4, f); fwrite(&riff, 4, 1, f); fwrite("WAVEfmt ", 1, 8, f); fwrite(&fmtLen, 4, 1, f);
  fwrite(&pcm, 2, 1, f); fwrite(&ch, 2, 1, f); fwrite(&rate, 4, 1, f); fwrite(&bps, 4, 1, f);
  fwrite(&align, 2, 1, f); fwrite(&bits, 2, 1, f); fwrite("data", 1, 4, f); fwrite(&data, 4, 1, f);
  fwrite(s.data(), 2, s.size(), f); fclose(f);
}

static std::wstring name(IMMDevice* d) {
  IPropertyStore* ps; PROPVARIANT v; PropVariantInit(&v);
  CHECK(d->OpenPropertyStore(STGM_READ, &ps)); CHECK(ps->GetValue(PKEY_Device_FriendlyName, &v));
  std::wstring n = v.pwszVal ? v.pwszVal : L""; PropVariantClear(&v); ps->Release(); return n;
}

static IMMDevice* findCapture(const char* match) {
  IMMDeviceEnumerator* e;
  CHECK(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, IID_PPV_ARGS(&e)));
  IMMDevice* dev = nullptr;
  if (!strcmp(match, "default")) { CHECK(e->GetDefaultAudioEndpoint(eCapture, eConsole, &dev)); }
  else {
    std::wstring want(match, match + strlen(match));
    for (auto& c : want) c = towlower(c);
    IMMDeviceCollection* col; UINT n;
    CHECK(e->EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE, &col)); CHECK(col->GetCount(&n));
    for (UINT i = 0; i < n && !dev; i++) {
      IMMDevice* d; CHECK(col->Item(i, &d));
      std::wstring nm = name(d); for (auto& c : nm) c = towlower(c);
      if (nm.find(want) != std::wstring::npos) dev = d; else d->Release();
    }
  }
  if (!dev) { fprintf(stderr, "no capture endpoint matches '%s'\n", match); exit(3); }
  fwprintf(stderr, L"endpoint: %ls\n", name(dev).c_str());
  return dev;
}

static void captureLoop(IAudioClient* ac, const char* out) {
  HANDLE ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  CHECK(ac->SetEventHandle(ev));
  IAudioCaptureClient* cc; CHECK(ac->GetService(IID_PPV_ARGS(&cc)));
  std::vector<int16_t> s;
  s.reserve(RATE * 2 * 600);
  uint64_t first = 0, packets = 0, silent = 0, filled = 0, badTs = 0;
  bool haveFirst = false;
  CHECK(ac->Start());
  while (!stopping) {
    WaitForSingleObject(ev, 100);
    UINT32 next;
    while (SUCCEEDED(cc->GetNextPacketSize(&next)) && next) {
      BYTE* b; UINT32 frames; DWORD flags; UINT64 qpc = 0;
      CHECK(cc->GetBuffer(&b, &frames, &flags, nullptr, &qpc));
      packets++;
      if (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) { badTs++; qpc = 0; }
      if (!haveFirst && qpc) { first = qpc; haveFirst = true; }
      if (haveFirst && qpc) {
        // Where this packet belongs on the clock, in frames since the first sample
        int64_t at = (int64_t)((qpc - first) * RATE / 10000000ull);
        int64_t have = (int64_t)(s.size() / 2);
        if (at - have > (int64_t)(RATE / 50)) {  // more than 20 ms missing: silence until it
          s.insert(s.end(), (size_t)(at - have) * 2, 0);
          filled += at - have;
        }
      }
      if (haveFirst) {
        if (flags & AUDCLNT_BUFFERFLAGS_SILENT) { silent++; s.insert(s.end(), frames * 2, 0); }
        else s.insert(s.end(), (int16_t*)b, (int16_t*)b + frames * 2);
      }
      CHECK(cc->ReleaseBuffer(frames));
    }
  }
  ac->Stop();
  writeWav(out, s);
  std::string meta = std::string(out) + ".json";
  FILE* f = fopen(meta.c_str(), "w");
  if (!f) { perror(meta.c_str()); exit(2); }
  fprintf(f, "{\"first_qpc_100ns\": %llu, \"frames\": %llu, \"packets\": %llu, \"silent_packets\": %llu, "
             "\"filled_frames\": %llu, \"timestamp_errors\": %llu}\n",
          (unsigned long long)first, (unsigned long long)(s.size() / 2), (unsigned long long)packets,
          (unsigned long long)silent, (unsigned long long)filled, (unsigned long long)badTs);
  fclose(f);
  fprintf(stderr, "%s: %.2f s, %llu packets (%llu silent), %llu frames of gaps filled\n", out, s.size() / 2.0 / RATE,
          (unsigned long long)packets, (unsigned long long)silent, (unsigned long long)filled);
}

struct Done : IActivateAudioInterfaceCompletionHandler {
  HANDLE ev = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  ULONG STDMETHODCALLTYPE AddRef() override { return 1; }
  ULONG STDMETHODCALLTYPE Release() override { return 1; }
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID id, void** p) override {
    if (id == IID_IUnknown || id == __uuidof(IActivateAudioInterfaceCompletionHandler) || id == IID_IAgileObject_) { *p = this; return S_OK; }
    *p = nullptr; return E_NOINTERFACE;
  }
  HRESULT STDMETHODCALLTYPE ActivateCompleted(IActivateAudioInterfaceAsyncOperation*) override { SetEvent(ev); return S_OK; }
};

static void loopback(DWORD pid, const char* out) {
  ACT_PARAMS p{ACT_PROCESS_LOOPBACK, pid, PL_INCLUDE_TREE};
  PROPVARIANT pv; PropVariantInit(&pv);
  pv.vt = VT_BLOB; pv.blob.cbSize = sizeof p; pv.blob.pBlobData = (BYTE*)&p;
  Done done; IActivateAudioInterfaceAsyncOperation* op;
  CHECK(ActivateAudioInterfaceAsync(L"VAD\\Process_Loopback", __uuidof(IAudioClient), &pv, &done, &op));
  WaitForSingleObject(done.ev, INFINITE);
  HRESULT hr; IUnknown* u; CHECK(op->GetActivateResult(&hr, &u)); CHECK(hr);
  IAudioClient* ac; CHECK(u->QueryInterface(IID_PPV_ARGS(&ac)));
  WAVEFORMATEX f = fmt48k();
  CHECK(ac->Initialize(AUDCLNT_SHAREMODE_SHARED,
                       AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                       2000000, 0, &f, nullptr));
  captureLoop(ac, out);
}

static void rec(const char* dev, const char* out) {
  IMMDevice* d = findCapture(dev);
  IAudioClient* ac; CHECK(d->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, (void**)&ac));
  WAVEFORMATEX f = fmt48k();
  CHECK(ac->Initialize(AUDCLNT_SHAREMODE_SHARED,
                       AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                       2000000, 0, &f, nullptr));
  captureLoop(ac, out);
}

int main(int argc, char** argv) {
  CHECK(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
  // Stop when stdin closes (the stand-in drops its end of the pipe), or on any read error
  std::thread([] {
    HANDLE in = GetStdHandle(STD_INPUT_HANDLE);
    char buf[64]; DWORD n;
    while (ReadFile(in, buf, sizeof buf, &n, nullptr) && n) {}
    stopping = true;
  }).detach();
  std::string c = argc > 1 ? argv[1] : "";
  if (c == "loopback" && argc == 4) loopback((DWORD)atoi(argv[2]), argv[3]);
  else if (c == "rec" && argc == 4) rec(argv[2], argv[3]);
  else { fprintf(stderr, "usage: wasrec loopback <pid> <out.wav> | wasrec rec <device|default> <out.wav>\n"); return 1; }
  return 0;
}
