// vkrecv: the video half of Nightcap's e2e stand-in recorder on Linux.
//
// Speaks obs-vkcapture's socket protocol (abstract socket
// "/com/obsproject/vkcapture"), receives the game's exported swapchain copy as
// a dmabuf, imports it with EGL into a GL texture, copies it GPU-to-GPU into a
// CUDA frame and encodes it with NVENC (FFmpeg's h264_nvenc/hevc_nvenc), at a
// constant frame rate: every 1/fps it encodes whatever the image holds.
//
//   vkrecv <out.h264|out.hevc> <seconds|0> [fps] [h264_nvenc|hevc_nvenc] [gop]
//
// 0 seconds records until the game disconnects, or until SIGINT/SIGTERM.
// Writes <out>.json once done: the CLOCK_REALTIME of the first frame (frame k
// was taken at start + k/fps), the frame count, rate and size. The stand-in
// aligns its audio to that. From the spike for "Spike: does the isolated Linux
// session capture video, per-app audio and NVENC headlessly?" (#14).
//
// VKRECV_DROP=<at_s>:<len_s> skips encoding for len_s seconds from at_s (a
// deliberately broken recorder: the footage loses those frames).
#define _GNU_SOURCE
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GL/gl.h>
#include <GL/glext.h>
#include <cuda.h>
#include <cudaGL.h>
#include <cudaEGL.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_cuda.h>
#include <libavutil/opt.h>
#include <errno.h>
#include <signal.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

// --- obs-vkcapture protocol (src/capture.h, v1.5.6) ---
struct capture_client_data {
  uint8_t type;
  char exe[48];
  uint8_t padding[79];
} __attribute__((packed));
struct capture_texture_data {
  uint8_t type;
  uint8_t nfd;
  int32_t width, height, format;
  int32_t strides[4], offsets[4];
  uint64_t modifier;
  uint32_t winid;
  uint8_t flip;
  uint32_t color_space;
  uint8_t padding[65];
} __attribute__((packed));
struct capture_control_data {
  uint8_t capturing, no_modifiers, linear, map_host;
  uint8_t device_uuid[16];
  uint8_t padding[12];
} __attribute__((packed));
_Static_assert(sizeof(struct capture_client_data) == 128, "client");
_Static_assert(sizeof(struct capture_texture_data) == 128, "texture");
_Static_assert(sizeof(struct capture_control_data) == 32, "control");

static double t0;
static volatile sig_atomic_t stop;
static void on_signal(int s) { (void)s; stop = 1; }
static double realtime(void) {
  struct timespec ts;
  clock_gettime(CLOCK_REALTIME, &ts);
  return ts.tv_sec + ts.tv_nsec / 1e9;
}
static double now(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return ts.tv_sec + ts.tv_nsec / 1e9;
}
#define LOG(...) (fprintf(stderr, "[vkrecv %7.3f] ", now() - t0), fprintf(stderr, __VA_ARGS__), fputc('\n', stderr))
#define DIE(...) (LOG(__VA_ARGS__), exit(1))
#define CU(x) do { CUresult r_ = (x); if (r_ != CUDA_SUCCESS) { const char *s_; cuGetErrorString(r_, &s_); DIE("%s: %s", #x, s_); } } while (0)

static EGLDisplay dpy;

static void egl_init(void) {
  PFNEGLQUERYDEVICESEXTPROC qd = (void *)eglGetProcAddress("eglQueryDevicesEXT");
  PFNEGLQUERYDEVICESTRINGEXTPROC qs = (void *)eglGetProcAddress("eglQueryDeviceStringEXT");
  PFNEGLGETPLATFORMDISPLAYEXTPROC gpd = (void *)eglGetProcAddress("eglGetPlatformDisplayEXT");
  EGLDeviceEXT devs[8];
  EGLint n = 0;
  if (!qd || !qd(8, devs, &n) || !n) DIE("eglQueryDevicesEXT failed");
  EGLDeviceEXT pick = devs[0];
  for (int i = 0; i < n; i++) {
    const char *node = qs(devs[i], EGL_DRM_RENDER_NODE_FILE_EXT);
    const char *ext = qs(devs[i], EGL_EXTENSIONS);
    LOG("EGL device %d: render node %s%s", i, node ? node : "-",
        ext && strstr(ext, "EGL_NV_device_cuda") ? " (NVIDIA)" : "");
    if (ext && strstr(ext, "EGL_NV_device_cuda")) { pick = devs[i]; break; }
  }
  dpy = gpd(EGL_PLATFORM_DEVICE_EXT, pick, NULL);
  if (!eglInitialize(dpy, NULL, NULL)) DIE("eglInitialize failed");
  LOG("EGL %s / %s", eglQueryString(dpy, EGL_VENDOR), eglQueryString(dpy, EGL_VERSION));
  if (!eglBindAPI(EGL_OPENGL_API)) DIE("eglBindAPI failed");
  EGLContext ctx = eglCreateContext(dpy, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, NULL);
  if (ctx == EGL_NO_CONTEXT) DIE("eglCreateContext failed 0x%x", eglGetError());
  if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx)) DIE("eglMakeCurrent failed");
  LOG("GL %s", (const char *)glGetString(GL_RENDERER));
}

static int listen_abstract(const char *name) {
  int s = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  memcpy(a.sun_path + 1, name, strlen(name));
  if (bind(s, (struct sockaddr *)&a, sizeof(a.sun_family) + 1 + strlen(name)) < 0) DIE("bind: %s", strerror(errno));
  if (listen(s, 1) < 0) DIE("listen: %s", strerror(errno));
  return s;
}

int main(int argc, char **argv) {
  t0 = now();
  if (argc < 3) { fprintf(stderr, "usage: vkrecv <out> <seconds|0> [fps] [encoder] [gop]\n"); return 2; }
  struct sigaction sa = {.sa_handler = on_signal};
  sigaction(SIGINT, &sa, NULL);
  sigaction(SIGTERM, &sa, NULL);
  double drop_at = -1, drop_len = 0;
  if (getenv("VKRECV_DROP")) sscanf(getenv("VKRECV_DROP"), "%lf:%lf", &drop_at, &drop_len);
  const char *out = argv[1];
  double seconds = atof(argv[2]);
  int fps = argc > 3 ? atoi(argv[3]) : 60;
  const char *encname = argc > 4 ? argv[4] : "h264_nvenc";
  int gop = argc > 5 ? atoi(argv[5]) : fps * 3;
  if (seconds <= 0) seconds = 1e12;

  egl_init();
  uint8_t uuid[16] = {0};
  PFNGLGETUNSIGNEDBYTEI_VEXTPROC getuuid = (void *)eglGetProcAddress("glGetUnsignedBytei_vEXT");
  if (getuuid) getuuid(GL_DEVICE_UUID_EXT, 0, uuid);

  int ls = listen_abstract("/com/obsproject/vkcapture");
  LOG("listening on @/com/obsproject/vkcapture; waiting for a game");
  int c = accept4(ls, NULL, NULL, SOCK_CLOEXEC);
  if (c < 0 && stop) { LOG("stopped before a game connected"); return 3; }
  if (c < 0) DIE("accept: %s", strerror(errno));
  struct capture_client_data cd;
  if (recv(c, &cd, sizeof cd, MSG_WAITALL) != sizeof cd) DIE("short client data");
  cd.exe[47] = 0;
  LOG("client connected: exe=%s (first connect)", cd.exe);
  struct capture_control_data ctl = {.capturing = 1};
  memcpy(ctl.device_uuid, uuid, 16);
  send(c, &ctl, sizeof ctl, MSG_NOSIGNAL);

  struct capture_texture_data td;
  int fds[4] = {-1, -1, -1, -1};
  char cbuf[CMSG_SPACE(sizeof(int) * 4)];
  struct iovec io = {&td, sizeof td};
  struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = cbuf, .msg_controllen = sizeof cbuf};
  if (recvmsg(c, &m, MSG_WAITALL) != sizeof td) DIE("short texture data");
  struct cmsghdr *ch = CMSG_FIRSTHDR(&m);
  if (!ch || ch->cmsg_type != SCM_RIGHTS) DIE("no fds");
  memcpy(fds, CMSG_DATA(ch), sizeof(int) * td.nfd);
  LOG("texture: %dx%d fourcc %.4s modifier 0x%016llx planes %d stride %d flip %d (first texture)",
      td.width, td.height, (char *)&td.format, (unsigned long long)td.modifier, td.nfd, td.strides[0], td.flip);

  // dmabuf -> EGLImage -> GL texture
  EGLAttrib at[64];
  int k = 0;
  at[k++] = EGL_WIDTH; at[k++] = td.width;
  at[k++] = EGL_HEIGHT; at[k++] = td.height;
  at[k++] = EGL_LINUX_DRM_FOURCC_EXT; at[k++] = td.format;
  static const EGLAttrib pfd[4] = {EGL_DMA_BUF_PLANE0_FD_EXT, EGL_DMA_BUF_PLANE1_FD_EXT, EGL_DMA_BUF_PLANE2_FD_EXT, EGL_DMA_BUF_PLANE3_FD_EXT};
  static const EGLAttrib pof[4] = {EGL_DMA_BUF_PLANE0_OFFSET_EXT, EGL_DMA_BUF_PLANE1_OFFSET_EXT, EGL_DMA_BUF_PLANE2_OFFSET_EXT, EGL_DMA_BUF_PLANE3_OFFSET_EXT};
  static const EGLAttrib ppi[4] = {EGL_DMA_BUF_PLANE0_PITCH_EXT, EGL_DMA_BUF_PLANE1_PITCH_EXT, EGL_DMA_BUF_PLANE2_PITCH_EXT, EGL_DMA_BUF_PLANE3_PITCH_EXT};
  static const EGLAttrib plo[4] = {EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE2_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE3_MODIFIER_LO_EXT};
  static const EGLAttrib phi[4] = {EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE2_MODIFIER_HI_EXT, EGL_DMA_BUF_PLANE3_MODIFIER_HI_EXT};
  for (int i = 0; i < td.nfd; i++) {
    at[k++] = pfd[i]; at[k++] = fds[i];
    at[k++] = pof[i]; at[k++] = td.offsets[i];
    at[k++] = ppi[i]; at[k++] = td.strides[i];
    at[k++] = plo[i]; at[k++] = (EGLAttrib)(td.modifier & 0xffffffff);
    at[k++] = phi[i]; at[k++] = (EGLAttrib)(td.modifier >> 32);
  }
  at[k++] = EGL_NONE;
  EGLImage img = eglCreateImage(dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, at);
  if (img == EGL_NO_IMAGE) DIE("eglCreateImage(dmabuf) failed 0x%x", eglGetError());
  PFNGLEGLIMAGETARGETTEXTURE2DOESPROC target = (void *)eglGetProcAddress("glEGLImageTargetTexture2DOES");
  GLuint src;
  glGenTextures(1, &src);
  glBindTexture(GL_TEXTURE_2D, src);
  target(GL_TEXTURE_2D, img);
  if (glGetError()) DIE("glEGLImageTargetTexture2DOES failed");

  // CUDA can't register an EGLImage-backed texture: copy into a plain one per frame
  GLuint dst, fbo[2];
  glGenTextures(1, &dst);
  glBindTexture(GL_TEXTURE_2D, dst);
  glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, td.width, td.height, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
  PFNGLGENFRAMEBUFFERSPROC genfb = (void *)eglGetProcAddress("glGenFramebuffers");
  PFNGLBINDFRAMEBUFFERPROC bindfb = (void *)eglGetProcAddress("glBindFramebuffer");
  PFNGLFRAMEBUFFERTEXTURE2DPROC fbtex = (void *)eglGetProcAddress("glFramebufferTexture2D");
  PFNGLBLITFRAMEBUFFERPROC blit = (void *)eglGetProcAddress("glBlitFramebuffer");
  genfb(2, fbo);
  bindfb(GL_READ_FRAMEBUFFER, fbo[0]);
  fbtex(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, src, 0);
  bindfb(GL_DRAW_FRAMEBUFFER, fbo[1]);
  fbtex(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, dst, 0);

  // CUDA via FFmpeg's device, then register the GL texture
  AVBufferRef *dev = NULL;
  if (av_hwdevice_ctx_create(&dev, AV_HWDEVICE_TYPE_CUDA, NULL, NULL, 0) < 0) DIE("CUDA device failed");
  CUcontext cuctx = ((AVCUDADeviceContext *)((AVHWDeviceContext *)dev->data)->hwctx)->cuda_ctx;
  CU(cuCtxPushCurrent(cuctx));
  CUgraphicsResource res;
  if (getenv("VKRECV_DIRECT")) {
    // Try the EGLImage-backed texture itself (no blit)
    CUresult rr = cuGraphicsGLRegisterImage(&res, src, GL_TEXTURE_2D, CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY);
    const char *es; cuGetErrorString(rr, &es);
    LOG("direct registration of the EGLImage texture: %s", es);
    CUgraphicsResource eres;
    CUresult er = cuGraphicsEGLRegisterImage(&eres, img, CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY);
    cuGetErrorString(er, &es);
    LOG("cuGraphicsEGLRegisterImage on the EGLImage: %s", es);
    if (er == CUDA_SUCCESS) {
      CUeglFrame ef;
      er = cuGraphicsResourceGetMappedEglFrame(&ef, eres, 0, 0);
      cuGetErrorString(er, &es);
      LOG("  mapped EGL frame: %s (frameType %d = %s, %ux%u pitch %u)", es, ef.frameType,
          ef.frameType == CU_EGL_FRAME_TYPE_ARRAY ? "array" : "pitch", ef.width, ef.height, ef.pitch);
    }
    fflush(NULL);
    _exit(rr == CUDA_SUCCESS ? 0 : 3);
  }
  CU(cuGraphicsGLRegisterImage(&res, dst, GL_TEXTURE_2D, CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY));

  AVBufferRef *frames = av_hwframe_ctx_alloc(dev);
  AVHWFramesContext *fc = (AVHWFramesContext *)frames->data;
  fc->format = AV_PIX_FMT_CUDA;
  // GL_RGBA8 in memory: R,G,B,A bytes. The blit already swizzles BGRA sources.
  fc->sw_format = AV_PIX_FMT_RGB0;
  fc->width = td.width;
  fc->height = td.height;
  if (av_hwframe_ctx_init(frames) < 0) DIE("CUDA frames ctx failed");

  const AVCodec *codec = avcodec_find_encoder_by_name(encname);
  if (!codec) DIE("no encoder %s", encname);
  AVCodecContext *enc = avcodec_alloc_context3(codec);
  enc->width = td.width;
  enc->height = td.height;
  enc->time_base = (AVRational){1, fps};
  enc->framerate = (AVRational){fps, 1};
  enc->pix_fmt = AV_PIX_FMT_CUDA;
  enc->hw_frames_ctx = av_buffer_ref(frames);
  enc->gop_size = gop;
  enc->max_b_frames = 0;
  enc->bit_rate = 20000000;
  av_opt_set(enc->priv_data, "preset", "p4", 0);
  av_opt_set(enc->priv_data, "tune", "ll", 0);
  int r = avcodec_open2(enc, codec, NULL);
  if (r < 0) DIE("avcodec_open2(%s) failed: %s", encname, av_err2str(r));
  LOG("encoder %s open", encname);

  FILE *f = fopen(out, "wb");
  AVPacket *pkt = av_packet_alloc();
  AVFrame *fr = av_frame_alloc();
  int64_t n = 0, slot = 0, dropped = 0, bytes = 0;
  double first_pkt = -1, start = now(), start_real = realtime(), next = start;
  bool gone = false;
  while (!stop && !gone && now() - start < seconds) {
    // keep the control socket drained so the game sees us alive; EOF: the game is gone
    char drain[256];
    ssize_t got;
    while ((got = recv(c, drain, sizeof drain, MSG_DONTWAIT)) > 0) {}
    if (got == 0 || (got < 0 && errno != EAGAIN && errno != EWOULDBLOCK)) { LOG("game disconnected"); gone = true; break; }
    double at = slot++ / (double)fps;
    if (drop_at >= 0 && at >= drop_at && at < drop_at + drop_len) {
      dropped++;
      next += 1.0 / fps;
      double d = next - now();
      if (d > 0) usleep((useconds_t)(d * 1e6));
      continue;
    }

    blit(0, 0, td.width, td.height, 0, 0, td.width, td.height, GL_COLOR_BUFFER_BIT, GL_NEAREST);
    glFinish();
    av_frame_unref(fr);
    if (av_hwframe_get_buffer(frames, fr, 0) < 0) DIE("get_buffer failed");
    CUarray arr;
    CU(cuGraphicsMapResources(1, &res, 0));
    CU(cuGraphicsSubResourceGetMappedArray(&arr, res, 0, 0));
    CUDA_MEMCPY2D cp = {.srcMemoryType = CU_MEMORYTYPE_ARRAY, .srcArray = arr,
                        .dstMemoryType = CU_MEMORYTYPE_DEVICE, .dstDevice = (CUdeviceptr)fr->data[0],
                        .dstPitch = fr->linesize[0], .WidthInBytes = td.width * 4, .Height = td.height};
    CU(cuMemcpy2D(&cp));
    CU(cuGraphicsUnmapResources(1, &res, 0));
    fr->pts = n++;
    if (avcodec_send_frame(enc, fr) < 0) DIE("send_frame failed");
    while (avcodec_receive_packet(enc, pkt) == 0) {
      if (first_pkt < 0) { first_pkt = now(); LOG("first encoded packet (%d bytes)", pkt->size); }
      fwrite(pkt->data, 1, pkt->size, f);
      bytes += pkt->size;
      av_packet_unref(pkt);
    }
    next += 1.0 / fps;
    double d = next - now();
    if (d > 0) usleep((useconds_t)(d * 1e6));
  }
  avcodec_send_frame(enc, NULL);
  while (avcodec_receive_packet(enc, pkt) == 0) { fwrite(pkt->data, 1, pkt->size, f); bytes += pkt->size; av_packet_unref(pkt); }
  fclose(f);
  double el = now() - start;
  LOG("encoded %lld frames in %.2f s (%.1f fps), %lld dropped on purpose, %.1f MB -> %s", (long long)n, el, n / el,
      (long long)dropped, bytes / 1e6, out);
  char meta[4096];
  snprintf(meta, sizeof meta, "%s.json", out);
  FILE *mf = fopen(meta, "w");
  if (!mf) DIE("%s: %s", meta, strerror(errno));
  fprintf(mf, "{\"start_realtime\": %.6f, \"frames\": %lld, \"fps\": %d, \"width\": %d, \"height\": %d, "
              "\"dropped\": %lld, \"encoder\": \"%s\", \"exe\": \"%s\"}\n",
          start_real, (long long)n, fps, td.width, td.height, (long long)dropped, encname, cd.exe);
  fclose(mf);
  ctl.capturing = 0;
  send(c, &ctl, sizeof ctl, MSG_NOSIGNAL);
  // Tear down in order; the default atexit order deadlocks in the NVIDIA
  // driver (CUDA threads vs. EGL), so leave with _exit once done.
  avcodec_free_context(&enc);
  av_frame_free(&fr);
  cuGraphicsUnregisterResource(res);
  av_buffer_unref(&frames);
  cuCtxPopCurrent(NULL);
  av_buffer_unref(&dev);
  eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
  eglTerminate(dpy);
  fflush(NULL);
  _exit(0);
}
