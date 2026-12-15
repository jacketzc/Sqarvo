#include "endpoint.hpp"
#include "endpoint_security_internal.hpp"

#include <aclapi.h>

#include <algorithm>
#include <charconv>
#include <memory>
#include <vector>

namespace sqarvo::rpc {
namespace {

using Failure = EndpointFailure;
[[noreturn]] void fail(Failure reason, DWORD code = ERROR_SUCCESS) {
    throw EndpointError(reason, code);
}

struct Close {
    void operator()(void* handle) const { CloseHandle(handle); }
};
using Handle = std::unique_ptr<void, Close>;

struct FreeLocal {
    void operator()(void* value) const { LocalFree(value); }
};

bool letter(wchar_t c) {
    return (c >= L'A' && c <= L'Z') || (c >= L'a' && c <= L'z');
}

void check_component(std::wstring_view name) {
    if (name.empty() || name.back() == L'.' || name.back() == L' ' ||
        name.find_first_of(L"\\/:*?\"<>|") != name.npos ||
        std::any_of(name.begin(), name.end(), [](wchar_t c) { return c < 32; })) {
        fail(Failure::unsafe_path);
    }
}

Handle open_path(const std::wstring& path, bool directory, DWORD access) {
    const DWORD share = FILE_SHARE_READ | FILE_SHARE_WRITE | (directory ? 0 : FILE_SHARE_DELETE);
    const auto raw = CreateFileW(path.c_str(), access, share, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (raw == INVALID_HANDLE_VALUE) {
        const auto code = GetLastError();
        fail(code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND ?
            Failure::unavailable : Failure::unsafe_path, code);
    }
    Handle handle(raw);
    BY_HANDLE_FILE_INFORMATION info{};
    if (GetFileType(raw) != FILE_TYPE_DISK || !GetFileInformationByHandle(raw, &info) ||
        (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) ||
        bool(info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != directory ||
        (!directory && info.nNumberOfLinks != 1)) {
        fail(Failure::unsafe_path);
    }

    // Check the resolved name of the same object before any payload read.
    std::wstring resolved(path.size() + 1, L'\0');
    const auto length = GetFinalPathNameByHandleW(raw, resolved.data(),
        static_cast<DWORD>(resolved.size()), FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    if (length != path.size() ||
        CompareStringOrdinal(path.data(), static_cast<int>(path.size()), resolved.data(),
            static_cast<int>(length), TRUE) != CSTR_EQUAL) {
        fail(Failure::unsafe_path);
    }
    return handle;
}

std::vector<BYTE> current_user() {
    HANDLE raw{};
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw)) {
        fail(Failure::system, GetLastError());
    }
    Handle token(raw);
    DWORD length{};
    if (GetTokenInformation(raw, TokenUser, nullptr, 0, &length) ||
        GetLastError() != ERROR_INSUFFICIENT_BUFFER || !length) {
        fail(Failure::system);
    }
    std::vector<BYTE> buffer(length);
    if (!GetTokenInformation(raw, TokenUser, buffer.data(), length, &length)) {
        fail(Failure::system, GetLastError());
    }
    return buffer;
}

void check_private(HANDLE handle, PSID user, BYTE flags) {
    PSID owner{};
    PACL acl{};
    PSECURITY_DESCRIPTOR raw{};
    const auto code = GetSecurityInfo(handle, SE_FILE_OBJECT,
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &owner, nullptr, &acl, nullptr, &raw);
    std::unique_ptr<void, FreeLocal> descriptor(raw);
    if (code != ERROR_SUCCESS) {
        fail(Failure::unsafe_path, code);
    }

    SECURITY_DESCRIPTOR_CONTROL control{};
    DWORD revision{};
    void* entry{};
    detail::require_owner(owner, user);
    if (!raw || !acl || !IsValidAcl(acl) ||
        !GetSecurityDescriptorControl(raw, &control, &revision) || !(control & SE_DACL_PROTECTED) ||
        acl->AceCount != 1 || !GetAce(acl, 0, &entry)) {
        fail(Failure::unsafe_path);
    }
    const auto& ace = *static_cast<const ACCESS_ALLOWED_ACE*>(entry);
    if (ace.Header.AceType != ACCESS_ALLOWED_ACE_TYPE || ace.Header.AceFlags != flags ||
        ace.Header.AceSize != offsetof(ACCESS_ALLOWED_ACE, SidStart) + GetLengthSid(user) ||
        ace.Mask != FILE_ALL_ACCESS || !EqualSid(const_cast<DWORD*>(&ace.SidStart), user)) {
        fail(Failure::unsafe_path);
    }
}

template<class Integer>
Integer decimal(std::string_view text) {
    Integer value{};
    const auto result = std::from_chars(text.data(), text.data() + text.size(), value);
    if (result.ec != std::errc{} || result.ptr != text.data() + text.size()) {
        fail(Failure::invalid_descriptor);
    }
    return value;
}

// The Rust publisher emits a flat object with ASCII strings and unsigned
// integers. Accept only this wire subset and reject duplicate/unknown fields.
class DescriptorReader {
public:
    explicit DescriptorReader(std::string_view input) : input_(input) {}

    bool take(char c) {
        trim();
        if (input_.empty() || input_.front() != c) return false;
        input_.remove_prefix(1);
        return true;
    }

    void expect(char c) {
        if (!take(c)) fail(Failure::invalid_descriptor);
    }

    std::string_view string() {
        expect('"');
        const auto end = input_.find('"');
        if (end == input_.npos) fail(Failure::invalid_descriptor);
        const auto value = input_.substr(0, end);
        for (unsigned char c : value) {
            if (c < 32 || c > 126 || c == '\\') fail(Failure::invalid_descriptor);
        }
        input_.remove_prefix(end + 1);
        return value;
    }

    std::string_view number() {
        trim();
        const auto value = input_.substr(0, input_.find_first_not_of("0123456789"));
        if (value.empty() || (value.size() > 1 && value.front() == '0')) {
            fail(Failure::invalid_descriptor);
        }
        input_.remove_prefix(value.size());
        return value;
    }

    bool finished() const { return input_.find_first_not_of(" \t\r\n") == input_.npos; }

private:
    void trim() {
        const auto first = input_.find_first_not_of(" \t\r\n");
        input_.remove_prefix(std::min(first, input_.size()));
    }

    std::string_view input_;
};

std::uint64_t ticks(FILETIME value) {
    return (std::uint64_t{value.dwHighDateTime} << 32) | value.dwLowDateTime;
}

std::uint64_t publication_time(std::string_view value) {
    if (value.size() < 20 || value.size() > 30 || value[4] != '-' || value[7] != '-' ||
        value[10] != 'T' || value[13] != ':' || value[16] != ':' || value.back() != 'Z' ||
        (value.size() != 20 && (value.size() < 22 || value[19] != '.'))) {
        fail(Failure::invalid_descriptor);
    }
    SYSTEMTIME time{};
    time.wYear = decimal<WORD>(value.substr(0, 4));
    time.wMonth = decimal<WORD>(value.substr(5, 2));
    time.wDay = decimal<WORD>(value.substr(8, 2));
    time.wHour = decimal<WORD>(value.substr(11, 2));
    time.wMinute = decimal<WORD>(value.substr(14, 2));
    time.wSecond = decimal<WORD>(value.substr(17, 2));
    FILETIME result{};
    if (!SystemTimeToFileTime(&time, &result)) fail(Failure::invalid_descriptor);
    std::uint32_t fraction{};
    if (value.size() != 20) {
        auto digits = value.substr(20, value.size() - 21);
        const auto significant = std::min<std::size_t>(7, digits.size());
        decimal<std::uint32_t>(digits);
        fraction = decimal<std::uint32_t>(digits.substr(0, significant));
        for (auto i = significant; i < 7; ++i) fraction *= 10;
    }
    return ticks(result) + fraction;
}

constexpr DWORD max_bytes = 16 * 1024;
struct Payload {
    std::array<char, max_bytes + 1> buffer;
    ~Payload() { SecureZeroMemory(buffer.data(), buffer.size()); }
};

} // namespace

EndpointError::EndpointError(EndpointFailure reason, DWORD code)
    : std::runtime_error("Local endpoint verification failed"), reason(reason), win32_code(code) {}

VerifiedEndpoint::VerifiedEndpoint(std::uint16_t port, std::string_view token) : port_(port) {
    std::copy(token.begin(), token.end(), token_.begin());
}

VerifiedEndpoint::~VerifiedEndpoint() {
    SecureZeroMemory(token_.data(), token_.size());
}

VerifiedEndpoint read_endpoint(const std::filesystem::path& launch_directory,
                               std::wstring_view endpoint_filename, HANDLE child_process) {
    const auto pid = GetProcessId(child_process);
    FILETIME created{}, exited{}, kernel{}, user_time{};
    if (!pid || !GetProcessTimes(child_process, &created, &exited, &kernel, &user_time) ||
        WaitForSingleObject(child_process, 0) != WAIT_TIMEOUT) {
        fail(Failure::wrong_instance);
    }

    FILETIME started{};
    GetSystemTimePreciseAsFileTime(&started);
    if (ticks(started) < ticks(created)) fail(Failure::clock_anomaly);

    const auto& directory = launch_directory.native();
    check_component(endpoint_filename);
    if (directory.size() < 4 || directory.size() + endpoint_filename.size() > 32000 ||
        !letter(directory[0]) || directory.substr(1, 2) != L":\\" ||
        GetDriveTypeW(directory.substr(0, 3).c_str()) != DRIVE_FIXED) {
        fail(Failure::unsafe_path);
    }

    std::wstring path = L"\\\\?\\" + directory;
    std::size_t start = 3;
    for (;;) {
        const auto end = directory.find(L'\\', start);
        const auto component = std::wstring_view(directory).substr(start, end - start);
        check_component(component);
        if (end == directory.npos) break;
        start = end + 1;
    }

    auto user_buffer = current_user();
    const auto user = reinterpret_cast<const TOKEN_USER*>(user_buffer.data())->User.Sid;
    const auto parent = open_path(path, true, FILE_READ_ATTRIBUTES | READ_CONTROL);
    check_private(parent.get(), user, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);
    path += L'\\';
    path.append(endpoint_filename);
    const auto file = open_path(path, false, GENERIC_READ);
    check_private(file.get(), user, 0);

    Payload payload;
    DWORD count{};
    if (!ReadFile(file.get(), payload.buffer.data(), max_bytes + 1, &count, nullptr)) {
        fail(Failure::system, GetLastError());
    }
    if (count > max_bytes) fail(Failure::invalid_descriptor);

    DescriptorReader reader({payload.buffer.data(), count});
    constexpr std::array<std::string_view, 8> keys{
        "transport", "host", "port", "token", "pid", "protocol_version", "service_version", "created_at"};
    std::array<std::string_view, keys.size()> fields{};
    reader.expect('{');
    do {
        const auto key = reader.string();
        const auto match = std::find(keys.begin(), keys.end(), key);
        if (match == keys.end()) fail(Failure::invalid_descriptor);
        const auto index = static_cast<std::size_t>(match - keys.begin());
        if (fields[index].data()) fail(Failure::invalid_descriptor);
        reader.expect(':');
        fields[index] = key == "port" || key == "pid" ? reader.number() : reader.string();
    } while (reader.take(','));
    reader.expect('}');
    const auto& [transport, host, port_text, token, pid_text, protocol, service, timestamp] = fields;
    if (!reader.finished() || transport != "tcp" || host != "127.0.0.1" || protocol != "v1" ||
        service.empty() || port_text.empty() || pid_text.empty() || token.size() != 64 ||
        token.find_first_not_of("0123456789abcdefABCDEF") != token.npos) {
        fail(Failure::invalid_descriptor);
    }
    const auto port = decimal<std::uint16_t>(port_text);
    if (!port) fail(Failure::invalid_descriptor);
    FILETIME now{};
    GetSystemTimePreciseAsFileTime(&now);
    const auto published = publication_time(timestamp);
    if (decimal<DWORD>(pid_text) != pid ||
        WaitForSingleObject(child_process, 0) != WAIT_TIMEOUT) {
        fail(Failure::wrong_instance);
    }
    if (ticks(now) < ticks(started) || published > ticks(now)) fail(Failure::clock_anomaly);
    // An older publication is indistinguishable from a stale descriptor.
    if (published < ticks(created)) fail(Failure::wrong_instance);
    return VerifiedEndpoint(port, token);
}

} // namespace sqarvo::rpc
