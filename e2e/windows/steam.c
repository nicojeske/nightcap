// The fake steam.exe: a process named like Steam's client that does nothing
// until it is killed, so "is Steam running?" checks see one. No window.
#include <windows.h>

int WINAPI WinMain(HINSTANCE inst, HINSTANCE prev, LPSTR line, int show) {
    (void)inst, (void)prev, (void)line, (void)show;
    Sleep(INFINITE);
    return 0;
}
