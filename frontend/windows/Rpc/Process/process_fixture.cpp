#include <windows.h>

#include <filesystem>
#include <fstream>
#include <string_view>

int wmain(int argc, wchar_t** argv) {
    if (argc != 7 || std::wstring_view(argv[1]) != L"--listen" ||
        std::wstring_view(argv[2]) != L"127.0.0.1:0" ||
        std::wstring_view(argv[3]) != L"--endpoint-file" ||
        std::wstring_view(argv[5]) != L"--parent-pid") return 2;

    const auto parent = OpenProcess(SYNCHRONIZE, FALSE, std::stoul(argv[6]));
    if (!parent) return 3;
    const std::filesystem::path endpoint(argv[4]);
    if (!(std::ofstream(endpoint) << "synthetic")) return 4;
    const auto signal = endpoint.parent_path() / L"exit";
    const bool job_only = GetEnvironmentVariableW(L"SQARVO_TEST_JOB_ONLY", nullptr, 0) != 0;
    if (job_only) {
        Sleep(15000);
        CloseHandle(parent);
        return 6;
    }
    for (int attempt = 0; attempt < 1000; ++attempt) {
        if (WaitForSingleObject(parent, 10) == WAIT_OBJECT_0 ||
            std::filesystem::exists(signal)) {
            CloseHandle(parent);
            return 0;
        }
    }
    CloseHandle(parent);
    return 5;
}
