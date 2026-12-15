#include "backend_process.hpp"

#include <sddl.h>
#include <objbase.h>

#include <cstdint>
#include <memory>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <vector>

namespace sqarvo::rpc {
namespace {

[[noreturn]] void fail(const char* operation, DWORD code = GetLastError()) {
    throw std::runtime_error(std::string(operation) + " (Win32 " + std::to_string(code) + ")");
}

struct Close {
    void operator()(HANDLE handle) const noexcept { CloseHandle(handle); }
};
struct FreeLocal {
    void operator()(void* memory) const noexcept { LocalFree(memory); }
};
using Handle = std::unique_ptr<void, Close>;

void check_path(const std::filesystem::path& path, bool directory) {
    const auto& name = path.native();
    if (!path.is_absolute() || name.size() < 3 || name[1] != L':' ||
        path != path.lexically_normal() ||
        name.find_first_of(L"\"/", 2) != std::wstring::npos ||
        name.find(L':', 2) != std::wstring::npos ||
        name.find(L'\0') != std::wstring::npos ||
        GetDriveTypeW(path.root_path().c_str()) != DRIVE_FIXED) {
        fail("Expected an absolute local path", ERROR_INVALID_NAME);
    }

    const DWORD attributes = GetFileAttributesW(path.c_str());
    if (attributes == INVALID_FILE_ATTRIBUTES) fail("Inspect companion path");
    if ((attributes & FILE_ATTRIBUTE_REPARSE_POINT) ||
        bool(attributes & FILE_ATTRIBUTE_DIRECTORY) != directory) {
        fail("Unexpected companion path type", ERROR_INVALID_NAME);
    }
    if (path != path.root_path()) check_path(path.parent_path(), true);
}

std::filesystem::path create_private_directory(const std::filesystem::path& root) {
    HANDLE raw_token{};
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw_token)) fail("Open process token");
    Handle token(raw_token);
    DWORD bytes{};
    if (GetTokenInformation(token.get(), TokenUser, nullptr, 0, &bytes) ||
        GetLastError() != ERROR_INSUFFICIENT_BUFFER) fail("Size process token");
    std::vector<unsigned char> info(bytes);
    if (!GetTokenInformation(token.get(), TokenUser, info.data(), bytes, &bytes))
        fail("Read process token");
    wchar_t* raw_sid{};
    if (!ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER*>(info.data())->User.Sid, &raw_sid))
        fail("Format owner SID");
    std::unique_ptr<wchar_t, FreeLocal> sid(raw_sid);
    const std::wstring sddl = L"O:" + std::wstring(sid.get()) + L"D:P(A;OICI;FA;;;" + sid.get() + L")";
    PSECURITY_DESCRIPTOR raw_security{};
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.c_str(), SDDL_REVISION_1, &raw_security, nullptr)) fail("Build private DACL");
    std::unique_ptr<void, FreeLocal> security(raw_security);
    SECURITY_ATTRIBUTES attributes{sizeof(SECURITY_ATTRIBUTES), security.get(), FALSE};

    GUID id{};
    if (FAILED(CoCreateGuid(&id))) throw std::runtime_error("Create launch ID");
    wchar_t name[39]{};
    if (!StringFromGUID2(id, name, 39)) throw std::runtime_error("Format launch ID");
    auto path = root / name;
    if (!CreateDirectoryW(path.c_str(), &attributes)) fail("Create private launch directory");
    return path;
}

struct DeleteAttributes {
    void operator()(LPPROC_THREAD_ATTRIBUTE_LIST attributes) const noexcept {
        DeleteProcThreadAttributeList(attributes);
    }
};

} // namespace

BackendProcess::BackendProcess(const std::filesystem::path& install_directory,
                               const std::filesystem::path& runtime_root) {
    auto install = install_directory;
    install.make_preferred();
    auto runtime = runtime_root;
    runtime.make_preferred();
    const auto binary = install / L"sqarvo-backend.exe";
    check_path(binary, false);
    check_path(runtime, true);

    Handle job(CreateJobObjectW(nullptr, nullptr));
    if (!job) fail("Create companion Job");
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!SetInformationJobObject(job.get(), JobObjectExtendedLimitInformation, &limits, sizeof(limits)))
        fail("Configure companion Job");

    Handle shutdown(CreateEventW(nullptr, TRUE, FALSE, nullptr));
    if (!shutdown) fail("Create companion shutdown event");
    HANDLE inherited{};
    const auto self = GetCurrentProcess();
    if (!DuplicateHandle(self, shutdown.get(), self, &inherited, SYNCHRONIZE, TRUE, 0))
        fail("Duplicate companion shutdown event");
    Handle child_event(inherited);

    // Assign at creation, so even a launcher crash cannot strand a suspended child.
    SIZE_T bytes{};
    if (InitializeProcThreadAttributeList(nullptr, 2, 0, &bytes) ||
        GetLastError() != ERROR_INSUFFICIENT_BUFFER) fail("Size process attributes");
    std::vector<unsigned char> storage(bytes);
    auto list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(storage.data());
    if (!InitializeProcThreadAttributeList(list, 2, 0, &bytes)) fail("Initialize process attributes");
    std::unique_ptr<std::remove_pointer_t<LPPROC_THREAD_ATTRIBUTE_LIST>, DeleteAttributes> attributes(list);
    auto job_handle = job.get();
    if (!UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST, &job_handle,
                                   sizeof(job_handle), nullptr, nullptr)) fail("Set companion Job attribute");
    if (!UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited,
                                   sizeof(inherited), nullptr, nullptr)) fail("Set companion handle list");

    directory_ = create_private_directory(runtime);
    const auto endpoint = directory_ / endpoint_filename();
    std::wstring command = L"\"" + binary.native() + L"\" --listen 127.0.0.1:0 --endpoint-file \"" +
                           endpoint.native() + L"\" --parent-pid " + std::to_wstring(GetCurrentProcessId()) +
                           L" --shutdown-event " + std::to_wstring(reinterpret_cast<std::uintptr_t>(inherited));
    STARTUPINFOEXW startup{};
    startup.StartupInfo.cb = sizeof(startup);
    startup.lpAttributeList = list;
    PROCESS_INFORMATION child{};
    if (!CreateProcessW(binary.c_str(), command.data(), nullptr, nullptr, TRUE,
                        CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT, nullptr,
                        install.c_str(), &startup.StartupInfo, &child)) fail("Start companion");
    CloseHandle(child.hThread);
    process_ = child.hProcess;
    job_ = job.release();
    shutdown_event_ = shutdown.release();
}

BackendProcess::~BackendProcess() {
    if (job_) CloseHandle(job_);
    CloseHandle(shutdown_event_);
    CloseHandle(process_);
}

bool BackendProcess::running() const noexcept {
    return WaitForSingleObject(process_, 0) == WAIT_TIMEOUT;
}

BackendProcess::StopResult BackendProcess::stop(DWORD grace_ms) noexcept {
    const DWORD timeout = grace_ms == INFINITE ? 5000 : grace_ms;
    if (!job_) {
        if (stop_result_ == StopResult::unconfirmed &&
            WaitForSingleObject(process_, timeout) == WAIT_OBJECT_0) {
            stop_result_ = StopResult::forced;
        }
        return stop_result_;
    }
    auto wait = WaitForSingleObject(process_, 0);
    if (wait == WAIT_TIMEOUT && SetEvent(shutdown_event_)) {
        wait = WaitForSingleObject(process_, timeout);
    }

    StopResult outcome = StopResult::unconfirmed;
    if (wait == WAIT_OBJECT_0) {
        DWORD code{};
        if (!GetExitCodeProcess(process_, &code)) return outcome;
        outcome = code == 0 ? StopResult::exited : StopResult::failed;
    }
    if (!CloseHandle(job_)) return StopResult::unconfirmed;
    job_ = nullptr;
    if (outcome == StopResult::unconfirmed &&
        WaitForSingleObject(process_, 5000) == WAIT_OBJECT_0) {
        outcome = StopResult::forced;
    }
    stop_result_ = outcome;
    return stop_result_;
}

} // namespace sqarvo::rpc
