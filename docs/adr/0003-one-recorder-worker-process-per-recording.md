# Record in worker processes apart from the main process, one per Game window

Nightcap is one program with one installer and one autostart entry, but recording runs in child processes of its own, **a worker per Game window, a new Recording per size**: the same binary, started with a worker subcommand. The worker captures the Game's video (the Linux layer's frames, or WGC on Windows) and the Tracks, then encodes and writes the chunks. The main process keeps the tray, game detection, the Buffer sweep, Markers, the IPC endpoint and the manifest repair after a crash. We chose this because FFmpeg and the NVIDIA driver run inside the recorder. In one process, a segfault there takes the tray and all of Nightcap down, and a hung NVENC call can't be cancelled, because a thread can't be killed. A worker can be killed. A worker that writes no chunk for about 10 s is killed, its Recording ends, and a new one starts. After 3 failures in one game run, Nightcap gives up on that run with a warning.

**Amendment (2026-12-27):** a window that changes its size keeps its worker, which finishes the Recording and starts the next one at the new size. A new worker would mean reopening the capture, the audio and the encoder and losing footage meanwhile. The main process treats each `recording` report as a new Recording: the Markers of the one before end there. A crash or a stall still costs only the Recording being written. A new Game window gets a new worker.

## Considered Options

- **One process with a watchdog thread** (the shape first chosen with the stack): abandon a stalled pipeline's thread and start over. A segfault still kills everything, and abandoned threads keep their GPU state and leak until a restart.
- **One shared recorder process** for all Recordings, apart from the tray: the tray survives, but one stuck encoder still stops every Recording, and killing it costs them all.

## Consequences

- Workers are tied to the main process (`PR_SET_PDEATHSIG` on Linux, a job object on Windows), so nothing records unsupervised. When the main process crashes, the workers die with it. Nightcap restarts itself, repairs the half-written Recordings and starts new ones for the Games that are still running.
- On Linux, the layer's frames (dmabuf plus sync fd) have to reach the worker, not just the main process.
