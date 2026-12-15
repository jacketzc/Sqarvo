#include "SqlFile.h"

#include <Windows.h>
#include <winternl.h>

#include <limits>

#include <algorithm>
#include <array>
#include <memory>
#include <string_view>

namespace sqarvo::sql_file {
#ifdef SQARVO_SQL_FILE_TEST
void AfterReadForTest();
#endif

namespace {

constexpr DWORD MaxFileBytes = 1024 * 1024;

struct CloseFile {
    void operator()(void* handle) const noexcept { CloseHandle(handle); }
};

bool IsWhitespace(wchar_t ch) {
    // Unicode White_Space, matching Rust str::trim.
    constexpr std::wstring_view spaces =
        L"\t\n\v\f\r \u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004"
        L"\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000";
    return spaces.find(ch) != std::wstring_view::npos;
}

std::wstring LocalNtPath(std::wstring_view path) {
    if (path.starts_with(LR"(\\?\)")) {
        path.remove_prefix(4);
    }
    const auto letter = path.empty() ? L'\0' : path.front();
    if (path.size() < 4 ||
        !((letter >= L'A' && letter <= L'Z') || (letter >= L'a' && letter <= L'z')) ||
        path[1] != L':' || path[2] != L'\\') {
        return {};
    }
    const auto suffix = path.substr(3);
    if (suffix.find_first_of(L":/") != std::wstring_view::npos ||
        suffix.find(L'\0') != std::wstring_view::npos) {
        return {};
    }
    for (auto components = suffix; !components.empty();) {
        const auto separator = components.find(L'\\');
        const auto component = components.substr(0, separator);
        if (component.empty() || component == L"." || component == L"..") {
            return {};
        }
        if (separator == std::wstring_view::npos) {
            break;
        }
        components.remove_prefix(separator + 1);
    }

    // Inspect the DOS device mapping without accessing a filesystem. Open the
    // resolved device directly, so a later drive remap cannot redirect the open.
    const wchar_t drive[] = {letter, L':', L'\0'};
    wchar_t mapping[1024]{};
    if (!QueryDosDeviceW(drive, mapping, static_cast<DWORD>(std::size(mapping)))) {
        return {};
    }
    const std::wstring_view device(mapping);
    constexpr std::wstring_view prefixes[] = {
        L"\\Device\\HarddiskVolume", L"\\Device\\CdRom", L"\\Device\\Floppy"
    };
    const bool localVolume = std::ranges::any_of(prefixes, [device](auto prefix) {
        if (!device.starts_with(prefix)) {
            return false;
        }
        const auto number = device.substr(prefix.size());
        return !number.empty() && std::ranges::all_of(number, [](wchar_t ch) {
            return ch >= L'0' && ch <= L'9';
        });
    });
    if (!localVolume ||
        device.size() + path.size() - 2 > std::numeric_limits<USHORT>::max() / sizeof(wchar_t)) {
        return {};
    }
    return std::wstring(device).append(path.substr(2));
}
Result ReadImpl(const std::filesystem::path& path, Purpose purpose, std::stop_token stop) {
    if (stop.stop_requested()) {
        return Error::Cancelled;
    }
    const auto extension = path.extension().native();
    if (extension.size() != 4 ||
        (extension[1] != L's' && extension[1] != L'S') ||
        (extension[2] != L'q' && extension[2] != L'Q') ||
        (extension[3] != L'l' && extension[3] != L'L')) {
        return Error::Extension;
    }
    auto native = LocalNtPath(path.native());
    if (native.empty()) {
        return Error::NotRegularFile;
    }
    if (stop.stop_requested()) {
        return Error::Cancelled;
    }

    const auto length = static_cast<USHORT>(native.size() * sizeof(wchar_t));
    UNICODE_STRING name{length, length, native.data()};
    OBJECT_ATTRIBUTES attributes{};
    InitializeObjectAttributes(&attributes, &name, OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
                               nullptr, nullptr);
    IO_STATUS_BLOCK io{};
    HANDLE handle = nullptr;
    // Refuse redirection at any ancestor and open a final reparse point itself
    // so its attributes can be rejected without touching the target.
    const NTSTATUS status = NtCreateFile(
        &handle, FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE, &attributes, &io,
        nullptr, 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, FILE_OPEN,
        FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT, nullptr, 0);
    if (status < 0) {
        return RtlNtStatusToDosError(status) == ERROR_REPARSE_POINT_ENCOUNTERED
            ? Error::NotRegularFile : Error::ReadFailed;
    }
    const std::unique_ptr<void, CloseFile> file(handle);
    if (GetFileType(file.get()) != FILE_TYPE_DISK) {
        return Error::NotRegularFile;
    }
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(file.get(), &info)) {
        return Error::ReadFailed;
    }
    if (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) {
        return Error::NotRegularFile;
    }
    if (info.nFileSizeHigh != 0 || info.nFileSizeLow > MaxFileBytes) {
        return Error::TooLarge;
    }

    std::string sql;
    sql.reserve(info.nFileSizeLow);
    std::array<char, 16 * 1024> chunk;
    for (;;) {
        if (stop.stop_requested()) {
            return Error::Cancelled;
        }
        // Probe one byte past the limit to detect growth after the size check.
        const auto remaining = MaxFileBytes + 1 - static_cast<DWORD>(sql.size());
        const auto request = std::min(remaining, static_cast<DWORD>(chunk.size()));
        DWORD count = 0;
        const BOOL read = ReadFile(file.get(), chunk.data(), request, &count, nullptr);
#ifdef SQARVO_SQL_FILE_TEST
        AfterReadForTest();
#endif
        if (stop.stop_requested()) {
            return Error::Cancelled;
        }
        if (!read) {
            return Error::ReadFailed;
        }
        if (count == 0) {
            break;
        }
        if (count == remaining) {
            return Error::TooLarge;
        }
        sql.append(chunk.data(), count);
    }

    constexpr std::string_view bom = "\xef\xbb\xbf";
    if (sql.starts_with(bom)) {
        sql.erase(0, bom.size());
    }
    if (sql.find('\0') != std::string::npos) {
        return Error::Encoding;
    }
    if (sql.empty()) {
        if (purpose == Purpose::Run) {
            return Error::EmptySql;
        }
        return sql;
    }

    const auto byteCount = static_cast<int>(sql.size());
    const int wideCount =
        MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, sql.data(), byteCount, nullptr, 0);
    if (wideCount == 0) {
        return Error::Encoding;
    }
    if (purpose == Purpose::Run) {
        std::wstring wide(static_cast<std::size_t>(wideCount), L'\0');
        if (!MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, sql.data(), byteCount,
                                 wide.data(), wideCount)) {
            return Error::Encoding;
        }
        if (std::ranges::all_of(wide, IsWhitespace)) {
            return Error::EmptySql;
        }
    }
    return sql;
}

} // namespace

Result Read(const std::filesystem::path& path, Purpose purpose, std::stop_token stop) {
    auto result = ReadImpl(path, purpose, stop);
    if (stop.stop_requested()) {
        return Error::Cancelled;
    }
    return result;
}

} // namespace sqarvo::sql_file
