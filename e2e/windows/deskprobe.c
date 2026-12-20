// deskprobe <json-out> <seconds>: proves a program runs on the test user's
// desktop. Opens a solid magenta window at (100,100) 800x600, waits a second,
// writes what it sees about itself to <json-out>, then keeps the window up for
// <seconds> so the host can screenshot it, and exits 0.
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>

static LRESULT CALLBACK proc(HWND w, UINT m, WPARAM wp, LPARAM lp) {
    if (m == WM_PAINT) {
        PAINTSTRUCT ps;
        HDC dc = BeginPaint(w, &ps);
        HBRUSH b = CreateSolidBrush(RGB(255, 0, 255));
        FillRect(dc, &ps.rcPaint, b);
        DeleteObject(b);
        EndPaint(w, &ps);
        return 0;
    }
    if (m == WM_TIMER && wp == 2) {
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(w, m, wp, lp);
}

static void report(HWND w, const char *path) {
    DWORD session = 0, len = 0;
    ProcessIdToSessionId(GetCurrentProcessId(), &session);
    TOKEN_ELEVATION el = {0};
    HANDLE tok;
    if (OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &tok)) {
        GetTokenInformation(tok, TokenElevation, &el, sizeof el, &len);
        CloseHandle(tok);
    }
    char desk[64] = "";
    GetUserObjectInformationA(GetThreadDesktop(GetCurrentThreadId()), UOI_NAME, desk, sizeof desk, &len);
    char user[64] = "";
    len = sizeof user;
    GetUserNameA(user, &len);
    FILE *f = fopen(path, "w");
    if (!f) return;
    fprintf(f,
            "{\"session\": %lu, \"elevated\": %s, \"desktop\": \"%s\", \"user\": \"%s\", \"visible\": %s, "
            "\"foreground\": %s, \"screen\": [%d, %d]}\n",
            session, el.TokenIsElevated ? "true" : "false", desk, user, IsWindowVisible(w) ? "true" : "false",
            GetForegroundWindow() == w ? "true" : "false", GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN));
    fclose(f);
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: deskprobe <json-out> <seconds>\n");
        return 2;
    }
    WNDCLASSW wc = {0};
    wc.lpfnWndProc = proc;
    wc.hInstance = GetModuleHandleW(NULL);
    wc.lpszClassName = L"nightcap-deskprobe";
    wc.hCursor = LoadCursor(NULL, IDC_ARROW);
    RegisterClassW(&wc);
    HWND w = CreateWindowExW(0, wc.lpszClassName, L"nightcap-deskprobe", WS_POPUP | WS_VISIBLE, 100,
                             100, 800, 600, NULL, NULL, wc.hInstance, NULL);
    if (!w) return 1;
    SetForegroundWindow(w);
    UpdateWindow(w);
    SetTimer(w, 1, 1000, NULL);
    SetTimer(w, 2, (UINT)(atof(argv[2]) * 1000), NULL);
    MSG m;
    int reported = 0;
    while (GetMessageW(&m, NULL, 0, 0) > 0) {
        if (m.message == WM_TIMER && m.wParam == 1 && !reported) {
            report(w, argv[1]);
            reported = 1;
            KillTimer(w, 1);
            continue;
        }
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    return 0;
}
