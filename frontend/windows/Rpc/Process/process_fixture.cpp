#include <windows.h>

#include <cstdint>
#include <filesystem>
#include <fstream>
#include <string_view>

int wmain(int argc, wchar_t** argv) {
    if (argc != 9 || std::wstring_view(argv[1]) != L"--listen" ||
        std::wstring_view(argv[2]) != L"127.0.0.1:0" ||
        std::wstring_view(argv[3]) != L"--endpoint-file" ||
        std::wstring_view(argv[5]) != L"--parent-pid" ||
        std::wstring_view(argv[7]) != L"--shutdown-event") return 2;

    const auto shutdown = reinterpret_cast<HANDLE>(static_cast<std::uintptr_t>(std::stoull(argv[8])));
    if (WaitForSingleObject(shutdown, 0) == WAIT_FAILED) return 3;
    if (SetEvent(shutdown) || GetLastError() != ERROR_ACCESS_DENIED) return 4;
    if (WaitForSingleObject(shutdown, 0) != WAIT_TIMEOUT) return 5;

    const auto parent = OpenProcess(SYNCHRONIZE, FALSE, std::stoul(argv[6]));
    if (!parent) return 7;
    const std::filesystem::path endpoint(argv[4]);
    if (!(std::ofstream(endpoint) << "synthetic")) return 8;
    if (GetEnvironmentVariableW(L"SQARVO_TEST_JOB_ONLY", nullptr, 0) != 0) {
        Sleep(15000);
        return 6;
    }

    const HANDLE signals[]{parent, shutdown};
    const auto wait = WaitForMultipleObjects(2, signals, FALSE, 10000);
    if (wait == WAIT_OBJECT_0) return 0;
    if (wait != WAIT_OBJECT_0 + 1) return 9;
    if (std::filesystem::exists(endpoint.parent_path() / L"hang")) {
        Sleep(15000);
        return 6;
    }
    if (std::filesystem::exists(endpoint.parent_path() / L"fail")) return 17;
    return 0;
}
