#include "SqlFile.h"

#include <Windows.h>

#include <algorithm>
#include <array>
#include <memory>
#include <string_view>

namespace sqarvo::sql_file {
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

} // namespace

Result Read(const std::filesystem::path& path, Purpose purpose, std::stop_token stop) {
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
    if (path.native().find(L'\0') != std::wstring::npos) {
        return Error::ReadFailed;
    }

    const DWORD attributes = GetFileAttributesW(path.c_str());
    if (attributes == INVALID_FILE_ATTRIBUTES) {
        return Error::ReadFailed;
    }
    if (attributes & FILE_ATTRIBUTE_DIRECTORY) {
        return Error::NotRegularFile;
    }

    HANDLE handle = CreateFileW(path.c_str(), GENERIC_READ,
                                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                                nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (handle == INVALID_HANDLE_VALUE) {
        return stop.stop_requested() ? Error::Cancelled : Error::ReadFailed;
    }
    const std::unique_ptr<void, CloseFile> file(handle);
    if (GetFileType(file.get()) != FILE_TYPE_DISK) {
        return Error::NotRegularFile;
    }
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(file.get(), &info)) {
        return Error::ReadFailed;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) {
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
    if (stop.stop_requested()) {
        return Error::Cancelled;
    }
    return sql;
}

} // namespace sqarvo::sql_file
