#include "endpoint.hpp"

#include <objbase.h>
#include <sddl.h>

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

struct Fixture {
    fs::path dir;
    fs::path file;
    fs::path link;
    Fixture(SECURITY_ATTRIBUTES* security) {
        wchar_t temp[MAX_PATH]{};
        const auto length = GetTempPathW(MAX_PATH, temp);
        require(length && length < MAX_PATH, "temporary directory");
        GUID guid{};
        wchar_t name[40]{};
        require(SUCCEEDED(CoCreateGuid(&guid)) && StringFromGUID2(guid, name, 40), "fixture name");
        dir = fs::path(temp) / name;
        file = dir / L"endpoint.json";
        link = dir / L"alias.json";
        require(CreateDirectoryW(dir.c_str(), security), "create fixture directory");
    }
    ~Fixture() {
        DeleteFileW(link.c_str());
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
            std::wstring_view name = L"endpoint.json") {
    try {
        (void)read_endpoint(fixture.dir, name, GetCurrentProcess());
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
    GetSystemTime(&time);
    char timestamp[32]{};
    std::snprintf(timestamp, sizeof(timestamp), "%04u-%02u-%02uT%02u:%02u:%02u.%03uZ",
        unsigned(time.wYear), unsigned(time.wMonth), unsigned(time.wDay), unsigned(time.wHour),
        unsigned(time.wMinute), unsigned(time.wSecond), unsigned(time.wMilliseconds));
    return "{\"transport\":\"tcp\",\"host\":\"127.0.0.1\",\"port\":32123,\"token\":\"" +
        std::string(64, 'a') + "\",\"pid\":" + std::to_string(pid) +
        ",\"protocol_version\":\"v1\",\"service_version\":\"0.0.0\",\"created_at\":\"" +
        timestamp + "\"}";
}

} // namespace

int main() {
    try {
        const auto sid = user_sid();
        const auto owner = L"O:" + sid;
        Security directory(owner + L"D:P(A;OICI;FA;;;" + sid + L")");
        Security private_file(owner + L"D:P(A;;FA;;;" + sid + L")");
        Security broad_file(owner + L"D:P(A;;FA;;;" + sid + L")(A;;FR;;;WD)");
        Security broad_directory(owner + L"D:P(A;OICI;FA;;;" + sid + L")(A;;FR;;;WD)");
        const Fixture fixture(&directory.attributes);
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
        stale.replace(stale.rfind("\"") - 24, 24, "2000-01-01T00:00:00.000Z");
        fixture.write(stale, &private_file.attributes);
        reject(fixture, EndpointFailure::wrong_instance, "stale publication");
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
