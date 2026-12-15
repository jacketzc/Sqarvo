#include "backend_process.hpp"

#include <aclapi.h>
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

} // namespace

int wmain(int argc, wchar_t** argv) {
    try {
        require(argc == 3, "expected fixture and runtime root");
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

        require(bool(std::ofstream(first.launch_directory() / L"exit") << "exit"), "signal fixture exit");
        require(first.stop(5000) == BackendProcess::StopResult::exited, "expected natural fixture exit");
        DWORD code{};
        require(GetExitCodeProcess(first.child_process(), &code) && code == 0, "fixture exit code");
        require(first.stop(0) == BackendProcess::StopResult::exited, "stop must be repeatable");

        BackendProcess hung(argv[1], argv[2]);
        ready(hung);
        require(hung.stop(0) == BackendProcess::StopResult::forced, "expected Job fallback");
        require(!hung.running(), "fixture survived fallback");

        std::cout << "PASS relative path, private DACL, independent instances, natural exit and Job fallback\n";
        return 0;
    } catch (const std::exception& error) {
        std::cerr << "FAIL " << error.what() << '\n';
        return 1;
    }
}
