#define UNICODE
#define _UNICODE
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <strsafe.h>

static int launch_failed(DWORD error, BOOL show_message)
{
    if (show_message) {
        BOOL chinese_ui = PRIMARYLANGID(GetUserDefaultUILanguage()) == LANG_CHINESE;
        MessageBoxW(NULL, chinese_ui ? L"NetFacet 未能启动，请从开始菜单重试。" :
                    L"NetFacet could not start. Try opening it from the Start menu.",
                    L"NetFacet", MB_OK | MB_ICONERROR);
    }
    return (int)error;
}

static BOOL is_normal_user(void)
{
    HANDLE token;
    TOKEN_ELEVATION elevation;
    DWORD length;

    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
        return FALSE;
    }
    BOOL unelevated = GetTokenInformation(token, TokenElevation, &elevation,
                                         sizeof(elevation), &length) &&
                      !elevation.TokenIsElevated;
    CloseHandle(token);
    if (!unelevated) {
        return FALSE;
    }

    BYTE admin_sid[SECURITY_MAX_SID_SIZE];
    length = sizeof(admin_sid);
    BOOL admin;
    return CreateWellKnownSid(WinBuiltinAdministratorsSid, NULL, admin_sid, &length) &&
           CheckTokenMembership(NULL, admin_sid, &admin) && !admin;
}

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE previous, PWSTR mode, int show)
{
    UNREFERENCED_PARAMETER(instance);
    UNREFERENCED_PARAMETER(previous);
    UNREFERENCED_PARAMETER(show);

    if (wcscmp(mode, L"probe") == 0)
        return is_normal_user() ? 0 : ERROR_ELEVATION_REQUIRED;
    BOOL register_login = wcscmp(mode, L"register") == 0;
    if (!register_login && wcscmp(mode, L"open") != 0)
        return ERROR_INVALID_PARAMETER;

    // Setup probes the same launch context before offering its completion-page checkbox.
    if (!is_normal_user())
        return ERROR_ELEVATION_REQUIRED;

    WCHAR root[32768], app[32768], command[32768];
    DWORD length = GetModuleFileNameW(NULL, root, ARRAYSIZE(root));
    if (length == 0)
        return launch_failed(GetLastError(), !register_login);
    if (length >= ARRAYSIZE(root))
        return launch_failed(ERROR_INSUFFICIENT_BUFFER, !register_login);
    PWSTR separator = wcsrchr(root, L'\\');
    if (!separator)
        return launch_failed(ERROR_PATH_NOT_FOUND, !register_login);
    *separator = L'\0';
    if (FAILED(StringCchPrintfW(app, ARRAYSIZE(app), L"%s\\netfacet-app.exe", root)) ||
        FAILED(StringCchPrintfW(command, ARRAYSIZE(command), L"\"%s\"%s", app,
                                register_login ? L" --configure-autostart" : L"")))
        return launch_failed(ERROR_INSUFFICIENT_BUFFER, !register_login);

    STARTUPINFOW startup = { .cb = sizeof(startup) };
    PROCESS_INFORMATION process;
    if (!CreateProcessW(app, command, NULL, NULL, FALSE, 0, NULL, root, &startup, &process))
        return launch_failed(GetLastError(), !register_login);
    CloseHandle(process.hThread);
    DWORD result = 0;
    if (register_login && (WaitForSingleObject(process.hProcess, INFINITE) != WAIT_OBJECT_0 ||
                           !GetExitCodeProcess(process.hProcess, &result)))
        result = GetLastError();
    CloseHandle(process.hProcess);
    return (int)result;
}
