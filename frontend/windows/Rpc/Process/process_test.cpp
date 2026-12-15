#include "backend_process.hpp"

#include <aclapi.h>
#include <cstdint>
#include <memory>
#include <fstream>
#include <iostream>
#include <stdexcept>

using sqarvo::rpc::BackendProcess;

namespace {

void require(bool condition, const char* message) {
    if (!condition) throw std::runtime_error(message);
}

void ready(const BackendProcess& child) {
    auto endpoint = child.launch_directory() / child.endpoint_filename();
    for (int attempt = 0; attempt < 500; ++attempt) {
        require(child.running(), "fixture exited before publishing");
        if (std::filesystem::exists(endpoint)) return;
        Sleep(10);
    }
    throw std::runtime_error("fixture readiness timed out");
}

void check_acl(const std::filesystem::path& directory) {
    PACL acl{};
    PSID owner{};
    PSECURITY_DESCRIPTOR descriptor{};
    const auto result = GetNamedSecurityInfoW(directory.c_str(), SE_FILE_OBJECT,
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &owner, nullptr, &acl,
        nullptr, &descriptor);
    if (result != ERROR_SUCCESS) throw std::runtime_error("read launch directory DACL");
    SECURITY_DESCRIPTOR_CONTROL control{};
    DWORD revision{};
    void* entry{};
    const bool valid = owner && acl && acl->AceCount == 1 &&
        GetSecurityDescriptorControl(descriptor, &control, &revision) &&
        (control & SE_DACL_PROTECTED) && GetAce(acl, 0, &entry);
    bool matches = false;
    if (valid) {
        const auto* ace = static_cast<ACCESS_ALLOWED_ACE*>(entry);
        matches = ace->Header.AceType == ACCESS_ALLOWED_ACE_TYPE &&
            ace->Header.AceFlags == (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) &&
            ace->Mask == FILE_ALL_ACCESS && EqualSid(owner, const_cast<DWORD*>(&ace->SidStart));
    }
    LocalFree(descriptor);
    require(matches, "launch DACL is not private and inheritable");
}

constexpr DWORD launcher_crash_code = 73;

struct CloseHandleDeleter {
    void operator()(HANDLE handle) const noexcept { CloseHandle(handle); }
};
using Handle = std::unique_ptr<void, CloseHandleDeleter>;

int crash_launcher(const std::filesystem::path& fixture, const std::filesystem::path& exchange) {
    require(SetEnvironmentVariableW(L"SQARVO_TEST_JOB_ONLY", L"1"), "set fixture mode");
    BackendProcess child(fixture, exchange);
    ready(child);

    const auto pending = exchange / L"handle.pending";
    const auto published = exchange / L"handle.ready";
    const auto handle = reinterpret_cast<std::uintptr_t>(child.child_process());
    require(bool(std::ofstream(pending) << handle), "publish child handle");
    std::filesystem::rename(pending, published);
    for (int attempt = 0; attempt < 500; ++attempt) {
        if (std::filesystem::exists(exchange / L"crash")) ExitProcess(launcher_crash_code);
        Sleep(10);
    }
    return 7;
}

void check_launcher_crash(const std::filesystem::path& executable,
                          const std::filesystem::path& fixture, const BackendProcess& survivor) {
    const auto exchange = survivor.launch_directory();
    auto command = L"\"" + executable.native() + L"\" --crash-launcher \"" +
        fixture.native() + L"\" \"" + exchange.native() + L"\"";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION info{};
    require(CreateProcessW(executable.c_str(), command.data(), nullptr, nullptr,
        FALSE, CREATE_NO_WINDOW, nullptr, nullptr, &startup, &info), "start synthetic launcher");
    Handle launcher(info.hProcess);
    CloseHandle(info.hThread);

    const auto published = exchange / L"handle.ready";
    for (int attempt = 0; attempt < 500 && !std::filesystem::exists(published); ++attempt) {
        require(WaitForSingleObject(launcher.get(), 10) == WAIT_TIMEOUT, "launcher exited before handshake");
    }
    std::uintptr_t remote{};
    require(bool(std::ifstream(published) >> remote) && remote != 0, "read synthetic child handle");
    HANDLE local{};
    require(DuplicateHandle(launcher.get(), reinterpret_cast<HANDLE>(remote), GetCurrentProcess(),
        &local, SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, FALSE, 0), "retain synthetic child handle");
    Handle child(local);
    require(WaitForSingleObject(child.get(), 0) == WAIT_TIMEOUT, "child exited before launcher crash");

    require(bool(std::ofstream(exchange / L"crash") << "exit"), "trigger synthetic launcher crash");
    require(WaitForSingleObject(launcher.get(), 5000) == WAIT_OBJECT_0, "launcher crash timed out");
    DWORD code{};
    require(GetExitCodeProcess(launcher.get(), &code) && code == launcher_crash_code, "launcher exit code");
    require(WaitForSingleObject(child.get(), 5000) == WAIT_OBJECT_0, "launcher crash left an orphan");
    require(GetExitCodeProcess(child.get(), &code) && code != 6, "fixture escaped Job termination");
    require(survivor.running(), "launcher crash affected the other instance");
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc == 4 && std::wstring_view(argv[1]) == L"--crash-launcher")
            return crash_launcher(argv[2], argv[3]);
        require(argc == 4, "expected fixture, runtime root, and test executable");
        bool rejected = false;
        try {
            BackendProcess relative(L"synthetic", argv[2]);
        } catch (const std::runtime_error&) {
            rejected = true;
        }
        require(rejected, "relative executable accepted");
        BackendProcess first(argv[1], argv[2]);
        ready(first);
        check_acl(first.launch_directory());
        check_launcher_crash(argv[3], argv[1], first);

        HANDLE observer{};
        {
            BackendProcess second(argv[1], argv[2]);
            ready(second);
            require(first.launch_directory() != second.launch_directory(), "launch paths overlap");
            require(DuplicateHandle(GetCurrentProcess(), second.child_process(), GetCurrentProcess(),
                &observer, SYNCHRONIZE, FALSE, 0), "duplicate observation handle");
        }
        const auto wait = WaitForSingleObject(observer, 5000);
        CloseHandle(observer);
        require(wait == WAIT_OBJECT_0, "Job close failed to reap second fixture");
        require(first.running(), "Job close affected other fixture");

        require(first.stop(5000) == BackendProcess::StopResult::exited, "expected natural fixture exit");
        DWORD code{};
        require(GetExitCodeProcess(first.child_process(), &code) && code == 0, "fixture exit code");
        require(first.stop(0) == BackendProcess::StopResult::exited, "stop must be repeatable");

        BackendProcess peer(argv[1], argv[2]);
        ready(peer);
        BackendProcess failing(argv[1], argv[2]);
        ready(failing);
        require(bool(std::ofstream(failing.launch_directory() / L"fail") << "fail"), "select failure mode");
        require(failing.stop(5000) == BackendProcess::StopResult::failed, "nonzero exit treated as success");
        require(GetExitCodeProcess(failing.child_process(), &code) && code == 17, "unexpected failure code");
        require(failing.stop(0) == BackendProcess::StopResult::failed, "failure must be repeatable");
        require(peer.running(), "stop affected peer fixture");

        BackendProcess hung(argv[1], argv[2]);
        ready(hung);
        require(bool(std::ofstream(hung.launch_directory() / L"hang") << "hang"), "select hung mode");
        require(hung.stop(100) == BackendProcess::StopResult::forced, "expected Job fallback");
        require(!hung.running(), "fixture survived fallback");
        require(hung.stop(0) == BackendProcess::StopResult::forced, "fallback must be repeatable");
        require(peer.running(), "fallback affected peer fixture");
        require(peer.stop(5000) == BackendProcess::StopResult::exited, "peer did not stop independently");

        std::cout << "PASS relative path, private DACL, independent instances, natural exit, Job fallback and launcher crash isolation\n";
        return 0;
    } catch (const std::exception& error) {
        std::cerr << "FAIL " << error.what() << '\n';
        return 1;
    }
}
