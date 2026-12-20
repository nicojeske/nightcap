// ncrun <id>: runs C:\nightcap\run\<id>.cmd in the caller's session without a
// console window, its output to <id>.out, then its exit code to <id>.rc.
//
// The runner starts this through `schtasks /it`, which lands in the test
// user's console session. A plain `cmd /c` there would put a console window on
// the desktop, on top of the game window; this is a GUI-subsystem program and
// starts cmd with CREATE_NO_WINDOW, so only the windows the script opens show.
// <id>.rc is written last and atomically, so its presence means "finished".
#include <windows.h>
#include <stdio.h>

static void write_rc(const wchar_t *base, long code) {
    wchar_t tmp[MAX_PATH], rc[MAX_PATH];
    char text[32];
    DWORD n;
    swprintf(tmp, MAX_PATH, L"%ls.rc.tmp", base);
    swprintf(rc, MAX_PATH, L"%ls.rc", base);
    int len = snprintf(text, sizeof text, "%ld\r\n", code);
    HANDLE f = CreateFileW(tmp, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, 0, NULL);
    if (f == INVALID_HANDLE_VALUE) return;
    WriteFile(f, text, (DWORD)len, &n, NULL);
    CloseHandle(f);
    MoveFileExW(tmp, rc, MOVEFILE_REPLACE_EXISTING);
}

int WINAPI wWinMain(HINSTANCE inst, HINSTANCE prev, PWSTR line, int show) {
    (void)inst, (void)prev, (void)line, (void)show;
    int argc;
    wchar_t **argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv || argc != 2) return 2;

    wchar_t base[MAX_PATH], out[MAX_PATH], cmd[3 * MAX_PATH];
    swprintf(base, MAX_PATH, L"C:\\nightcap\\run\\%ls", argv[1]);
    swprintf(out, MAX_PATH, L"%ls.out", base);
    swprintf(cmd, 3 * MAX_PATH, L"cmd.exe /d /c \"%ls.cmd\"", base);

    SECURITY_ATTRIBUTES sa = {sizeof sa, NULL, TRUE};
    HANDLE o = CreateFileW(out, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, CREATE_ALWAYS, 0, NULL);
    HANDLE in = CreateFileW(L"NUL", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, 0, NULL);
    STARTUPINFOW si = {0};
    si.cb = sizeof si;
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = in;
    si.hStdOutput = o;
    si.hStdError = o;

    PROCESS_INFORMATION pi;
    long code;
    if (CreateProcessW(NULL, cmd, NULL, NULL, TRUE, CREATE_NO_WINDOW, NULL, L"C:\\nightcap", &si, &pi)) {
        DWORD c;
        WaitForSingleObject(pi.hProcess, INFINITE);
        GetExitCodeProcess(pi.hProcess, &c);
        code = (long)c;
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    } else {
        char msg[64];
        DWORD n;
        int len = snprintf(msg, sizeof msg, "ncrun: CreateProcess failed: %lu\r\n", GetLastError());
        WriteFile(o, msg, (DWORD)len, &n, NULL);
        code = 9009;
    }
    CloseHandle(o);
    CloseHandle(in);
    write_rc(base, code);
    return 0;
}
