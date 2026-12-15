#include "endpoint.hpp"
#include "endpoint_security_internal.hpp"

#include <objbase.h>
#include <sddl.h>
#include <winioctl.h>

#include <array>
#include <cstring>
#include <memory>

#include <cstdio>
#include <string>
#include <vector>

namespace {
using namespace sqarvo::rpc;
namespace fs = std::filesystem;

void require(bool ok, const char* label) {
    if (!ok) throw label;
}

std::wstring user_sid() {
    HANDLE token{};
    require(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token), "open token");
    DWORD length{};
    GetTokenInformation(token, TokenUser, nullptr, 0, &length);
    std::vector<BYTE> buffer(length);
    const auto ok = GetTokenInformation(token, TokenUser, buffer.data(), length, &length);
    CloseHandle(token);
    require(ok, "get SID");
    LPWSTR sid{};
    require(ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER*>(buffer.data())->User.Sid, &sid),
        "convert SID");
    std::wstring result(sid);
    LocalFree(sid);
    return result;
}

struct Security {
    SECURITY_ATTRIBUTES attributes{sizeof(SECURITY_ATTRIBUTES), nullptr, FALSE};
    explicit Security(const std::wstring& sddl) {
        require(ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.c_str(), SDDL_REVISION_1,
            &attributes.lpSecurityDescriptor, nullptr), "make ACL");
    }
    ~Security() { LocalFree(attributes.lpSecurityDescriptor); }
};

struct CloseHandleDeleter {
    void operator()(void* handle) const { CloseHandle(handle); }
};
using Handle = std::unique_ptr<void, CloseHandleDeleter>;

struct Fixture {
    fs::path dir;
    fs::path file;
    fs::path link;
    fs::path pending;
    Fixture(SECURITY_ATTRIBUTES* security) {
        wchar_t temp[MAX_PATH]{};
        const auto length = GetTempPathW(MAX_PATH, temp);
        require(length && length < MAX_PATH, "temporary directory");
        // Windows can supply TMP in 8.3 form. Build the synthetic launch
        // directory under its long name so the production reader can still
        // require an exact match with the normalized path on the open handle.
        wchar_t expanded[MAX_PATH]{};
        const auto count = GetLongPathNameW(temp, expanded, MAX_PATH);
        require(count && count < MAX_PATH, "expand fixture temporary directory");
        GUID guid{};
        wchar_t name[40]{};
        require(SUCCEEDED(CoCreateGuid(&guid)) && StringFromGUID2(guid, name, 40), "fixture name");
        dir = fs::path(expanded) / name;
        file = dir / L"endpoint.json";
        link = dir / L"alias.json";
        pending = dir / L"endpoint.json.sqarvo-pending";
        require(CreateDirectoryW(dir.c_str(), security), "create fixture directory");
    }
    ~Fixture() {
        RemoveDirectoryW(link.c_str());
        DeleteFileW(link.c_str());
        DeleteFileW(pending.c_str());
        DeleteFileW(file.c_str());
        RemoveDirectoryW(dir.c_str());
    }
    void write(std::string_view body, SECURITY_ATTRIBUTES* security) const {
        DeleteFileW(file.c_str());
        const auto handle = CreateFileW(file.c_str(), GENERIC_WRITE, 0, security,
            CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
        require(handle != INVALID_HANDLE_VALUE, "create synthetic descriptor");
        DWORD written{};
        const auto ok = WriteFile(handle, body.data(), static_cast<DWORD>(body.size()), &written, nullptr);
        CloseHandle(handle);
        require(ok && written == body.size(), "write synthetic descriptor");
    }
};

void reject(const Fixture& fixture, EndpointFailure reason, const char* label,
            std::wstring_view name = L"endpoint.json", HANDLE process = GetCurrentProcess()) {
    try {
        (void)read_endpoint(fixture.dir, name, process);
    } catch (const EndpointError& error) {
        if (error.reason != reason) {
            std::fprintf(stderr, "Unexpected category=%d win32=%lu\n", int(error.reason), error.win32_code);
            throw label;
        }
        std::printf("PASS %s\n", label);
        return;
    }
    throw label;
}

std::string descriptor(DWORD pid) {
    SYSTEMTIME time{};
    FILETIME precise{};
    GetSystemTimePreciseAsFileTime(&precise);
    require(FileTimeToSystemTime(&precise, &time), "format precise clock");
    const auto ticks = (std::uint64_t{precise.dwHighDateTime} << 32) | precise.dwLowDateTime;
    char timestamp[40]{};
    std::snprintf(timestamp, sizeof(timestamp), "%04u-%02u-%02uT%02u:%02u:%02u.%09uZ",
        unsigned(time.wYear), unsigned(time.wMonth), unsigned(time.wDay), unsigned(time.wHour),
        unsigned(time.wMinute), unsigned(time.wSecond), static_cast<unsigned>((ticks % 10000000) * 100));
    return "{\"transport\":\"tcp\",\"host\":\"127.0.0.1\",\"port\":32123,\"token\":\"" +
        std::string(64, 'a') + "\",\"pid\":" + std::to_string(pid) +
        ",\"protocol_version\":\"v1\",\"service_version\":\"0.0.0\",\"created_at\":\"" +
        timestamp + "\"}";
}

void test_publication(const Fixture& fixture, SECURITY_ATTRIBUTES* security) {
    wchar_t exe[MAX_PATH]{};
    const auto length = GetModuleFileNameW(nullptr, exe, MAX_PATH);
    require(length && length < MAX_PATH, "locate child executable");
    wchar_t command[] = L"endpoint_test --child";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process{};
    require(CreateProcessW(exe, command, nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
        nullptr, nullptr, &startup, &process), "start synthetic child");
    Handle child(process.hProcess);
    Handle thread(process.hThread);
    try {
        reject(fixture, EndpointFailure::unavailable, "child pending publication",
            L"endpoint.json", child.get());
        const auto raw = CreateFileW(fixture.pending.c_str(), GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, security,
            CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
        require(raw != INVALID_HANDLE_VALUE, "create private pending file");
        Handle publisher(raw);
        const auto body = descriptor(process.dwProcessId);
        DWORD written{};
        require(WriteFile(raw, body.data(), static_cast<DWORD>(body.size()), &written, nullptr) &&
            written == body.size() && FlushFileBuffers(raw), "flush private pending file");
        reject(fixture, EndpointFailure::unavailable, "pending name stays undiscoverable",
            L"endpoint.json", child.get());
        require(MoveFileExW(fixture.pending.c_str(), fixture.file.c_str(), 0), "atomic publication");
        const auto endpoint = read_endpoint(fixture.dir, L"endpoint.json", child.get());
        require(endpoint.port() == 32123 && endpoint.token() == std::string(64, 'a'), "read child publication");
        std::puts("PASS atomic publication with live child and retained publisher");
        reject(fixture, EndpointFailure::wrong_instance, "live publication rejected for another process");
        require(TerminateProcess(child.get(), 0) && WaitForSingleObject(child.get(), 5000) == WAIT_OBJECT_0,
            "stop synthetic child");
        reject(fixture, EndpointFailure::wrong_instance, "exited child",
            L"endpoint.json", child.get());
    } catch (...) {
        TerminateProcess(child.get(), 1);
        WaitForSingleObject(child.get(), 5000);
        throw;
    }
}

void test_reparse(const Fixture& fixture) {
    require(CreateDirectoryW(fixture.link.c_str(), nullptr), "create junction directory");
    const auto target = L"\\??\\" + fixture.dir.native();
    const auto name_bytes = static_cast<WORD>(target.size() * sizeof(wchar_t));
    struct MountPoint {
        DWORD tag;
        WORD data_length;
        WORD reserved;
        WORD substitute_offset;
        WORD substitute_length;
        WORD print_offset;
        WORD print_length;
        wchar_t path[MAX_PATH + 8];
    } data{};
    require(target.size() + 2 <= std::size(data.path), "junction target size");
    data.tag = IO_REPARSE_TAG_MOUNT_POINT;
    data.data_length = static_cast<WORD>(8 + name_bytes + 2 * sizeof(wchar_t));
    data.substitute_length = name_bytes;
    data.print_offset = static_cast<WORD>(name_bytes + sizeof(wchar_t));
    std::memcpy(data.path, target.data(), name_bytes);
    {
        const auto raw = CreateFileW(fixture.link.c_str(), GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
        require(raw != INVALID_HANDLE_VALUE, "open junction directory");
        Handle junction(raw);
        DWORD bytes{};
        require(DeviceIoControl(raw, FSCTL_SET_REPARSE_POINT, &data, 8 + data.data_length,
            nullptr, 0, &bytes, nullptr), "set temporary junction");
    }
    try {
        (void)read_endpoint(fixture.link, L"endpoint.json", GetCurrentProcess());
        throw "reparse directory accepted";
    } catch (const EndpointError& error) {
        require(error.reason == EndpointFailure::unsafe_path, "reparse directory rejection");
    }
    require(RemoveDirectoryW(fixture.link.c_str()), "remove junction");
    std::puts("PASS reparse directory");
}

void test_descriptor_owner(const std::wstring& sid) {
    PSID raw_user{};
    require(ConvertStringSidToSidW(sid.c_str(), &raw_user), "parse current user SID");
    const auto free_sid = [](void* value) { LocalFree(value); };
    const std::unique_ptr<void, decltype(free_sid)> user(raw_user, free_sid);

    const auto synthetic_sid = sid == L"S-1-5-21-1-2-3-424242"
        ? L"S-1-5-21-1-2-3-424243" : L"S-1-5-21-1-2-3-424242";
    const auto dacl = L"D:P(A;;FA;;;" + sid + L")";
    Security own(L"O:" + sid + dacl);
    Security foreign(std::wstring(L"O:") + synthetic_sid + dacl);
    PSID owner{};
    BOOL defaulted{};
    require(GetSecurityDescriptorOwner(own.attributes.lpSecurityDescriptor, &owner, &defaulted)
        && owner, "read matching descriptor owner");
    detail::require_owner(owner, user.get());
    std::puts("PASS security descriptor with current user owner");

    require(GetSecurityDescriptorOwner(foreign.attributes.lpSecurityDescriptor, &owner, &defaulted)
        && owner && IsValidSid(owner), "read synthetic descriptor owner");
    try {
        detail::require_owner(owner, user.get());
    } catch (const EndpointError& error) {
        require(error.reason == EndpointFailure::unsafe_path, "foreign descriptor rejection category");
        std::puts("PASS security descriptor with foreign owner rejected");
        return;
    }
    throw "accepted foreign descriptor owner";
}

void test_foreign_owner(const Fixture& fixture, const std::wstring& sid) {
    const auto foreign = sid == L"S-1-5-18" ? L"S-1-5-19" : L"S-1-5-18";
    Security security(std::wstring(L"O:") + foreign + L"D:P(A;;FA;;;" + sid + L")");
    const auto raw = CreateFileW(fixture.file.c_str(), GENERIC_READ, 0, &security.attributes,
        CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (raw == INVALID_HANDLE_VALUE) {
        const auto code = GetLastError();
        require(code == ERROR_INVALID_OWNER || code == ERROR_ACCESS_DENIED ||
            code == ERROR_PRIVILEGE_NOT_HELD, "create foreign owner fixture");
        std::printf("BLOCKED foreign owner fixture win32=%lu\n", code);
        return;
    }
    CloseHandle(raw);
    reject(fixture, EndpointFailure::unsafe_path, "foreign owner");
}

} // namespace

int main(int argc, char**) {
    if (argc == 2) {
        Sleep(30000);
        return 0;
    }
    try {
        const auto sid = user_sid();
        test_descriptor_owner(sid);
        const auto owner = L"O:" + sid;
        Security directory(owner + L"D:P(A;OICI;FA;;;" + sid + L")");
        Security private_file(owner + L"D:P(A;;FA;;;" + sid + L")");
        Security broad_file(owner + L"D:P(A;;FA;;;" + sid + L")(A;;FR;;;WD)");
        Security broad_directory(owner + L"D:P(A;OICI;FA;;;" + sid + L")(A;;FR;;;WD)");
        const Fixture fixture(&directory.attributes);
        {
            const Fixture publication(&directory.attributes);
            test_publication(publication, &private_file.attributes);
            test_reparse(publication);
        }
        {
            const Fixture foreign(&directory.attributes);
            test_foreign_owner(foreign, sid);
        }
        reject(fixture, EndpointFailure::unavailable, "missing descriptor");
        const auto valid = descriptor(GetCurrentProcessId());
        fixture.write(valid, &private_file.attributes);
        const auto publisher = CreateFileW(fixture.file.c_str(), GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING, 0, nullptr);
        require(publisher != INVALID_HANDLE_VALUE, "retain publisher handle");
        try {
            const auto endpoint = read_endpoint(fixture.dir, L"endpoint.json", GetCurrentProcess());
            require(endpoint.port() == 32123 && endpoint.token() == std::string(64, 'a'), "valid descriptor");
        } catch (...) {
            CloseHandle(publisher);
            throw;
        }
        CloseHandle(publisher);
        std::puts("PASS valid descriptor");
        reject(fixture, EndpointFailure::unsafe_path, "parent traversal", L"..\\endpoint.json");
        reject(fixture, EndpointFailure::unsafe_path, "alternate stream", L"endpoint.json:stream");
        require(CreateHardLinkW(fixture.link.c_str(), fixture.file.c_str(), nullptr), "create hardlink");
        reject(fixture, EndpointFailure::unsafe_path, "hardlinked descriptor");
        require(DeleteFileW(fixture.link.c_str()), "remove hardlink");

        fixture.write(valid, &broad_file.attributes);
        reject(fixture, EndpointFailure::unsafe_path, "extra ACE");
        fixture.write(valid, nullptr);
        reject(fixture, EndpointFailure::unsafe_path, "inherited DACL");
        const Fixture broad(&broad_directory.attributes);
        broad.write(valid, &private_file.attributes);
        reject(broad, EndpointFailure::unsafe_path, "nonprivate launch directory");

        fixture.write(descriptor(GetCurrentProcessId() + 1), &private_file.attributes);
        reject(fixture, EndpointFailure::wrong_instance, "different PID");
        auto stale = valid;
        stale.replace(stale.rfind("\"") - 30, 30, "2000-01-01T00:00:00.000Z");
        fixture.write(stale, &private_file.attributes);
        reject(fixture, EndpointFailure::wrong_instance, "stale publication");
        auto future = valid;
        future.replace(future.rfind("\"") - 30, 30, "9999-01-01T00:00:00.000000001Z");
        fixture.write(future, &private_file.attributes);
        reject(fixture, EndpointFailure::clock_anomaly, "publication ahead of reader clock");
        auto payload = valid;
        payload.replace(payload.find("127.0.0.1"), 9, "localhost");
        fixture.write(payload, &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "hostname");
        payload = valid;
        payload.replace(payload.find("\"v1\""), 4, "\"v2\"");
        fixture.write(payload, &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "unknown protocol");
        fixture.write(valid.substr(0, valid.size() - 1) + ",\"port\":32123}", &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "duplicate field");
        fixture.write(valid.substr(0, valid.size() - 1) + ",\"other\":0}", &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "unknown field");
        const auto reject_port = [&](std::string_view replacement, const char* label) {
            auto malformed = valid;
            malformed.replace(malformed.find("32123"), 5, replacement);
            fixture.write(malformed, &private_file.attributes);
            reject(fixture, EndpointFailure::invalid_descriptor, label);
        };
        reject_port("\"32123\"", "quoted integer");
        reject_port("032123", "leading-zero integer");
        reject_port("32123.0", "fractional spelling");
        reject_port("32123e0", "exponent spelling");
        reject_port("-32123", "signed integer");
        reject_port("null", "null value");
        reject_port("[32123]", "array value");
        payload = valid;
        payload.replace(payload.find("tcp"), 3, "\\u0074cp");
        fixture.write(payload, &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "escaped string");
        payload = valid;
        payload.replace(payload.find("service_version"), 15, "transport");
        fixture.write(payload, &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "duplicate replaces required field");
        payload = valid;
        payload.erase(payload.find(','), 1);
        fixture.write(payload, &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "missing comma");
        fixture.write(valid.substr(0, valid.size() - 1) + ",}", &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "trailing comma");
        fixture.write(valid + "{}", &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "trailing document");
        fixture.write(valid + std::string(16384, ' '), &private_file.attributes);
        reject(fixture, EndpointFailure::invalid_descriptor, "oversized descriptor");
        return 0;
    } catch (const EndpointError& error) {
        std::fprintf(stderr, "Endpoint failure category=%d win32=%lu\n", int(error.reason), error.win32_code);
    } catch (const char* label) {
        std::fprintf(stderr, "FAIL %s\n", label);
    }
    return 1;
}
