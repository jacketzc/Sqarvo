#include "SqlFile.h"

#include <Windows.h>

#include <fstream>
#include <iostream>
#include <random>
#include <stdexcept>
#include <string_view>

namespace sqarvo::sql_file {
thread_local std::stop_source* stopAfterRead = nullptr;

void AfterReadForTest() {
    if (stopAfterRead) {
        stopAfterRead->request_stop();
        stopAfterRead = nullptr;
    }
}
} // namespace sqarvo::sql_file

namespace {
namespace fs = std::filesystem;
using namespace sqarvo::sql_file;

class Fixture {
public:
    Fixture() {
        const auto candidate = fs::temp_directory_path() /
            (L"sqarvo-sql-file-" + std::to_wstring(std::random_device{}()));
        if (!fs::create_directory(candidate)) {
            throw std::runtime_error("fixture directory collision");
        }
        directory = candidate;
        path = directory / L"\u6570\u636e-\U0001f680.SQL";
    }

    ~Fixture() {
        std::error_code error;
        fs::remove(path, error);
        fs::remove(directory, error);
    }

    void Write(std::string_view bytes) const {
        std::ofstream file(path, std::ios::binary | std::ios::trunc);
        file.exceptions(std::ios::failbit | std::ios::badbit);
        file.write(bytes.data(), static_cast<std::streamsize>(bytes.size()));
        file.close();
    }

    fs::path directory;
    fs::path path;
};

void Check(bool passed, const char* label) {
    if (!passed) {
        throw std::runtime_error(label);
    }
    std::cout << "PASS " << label << '\n';
}

void TestRead() {
    constexpr std::size_t limit = 1024 * 1024;
    Fixture fixture;
    const auto& path = fixture.path;

    Check(Read(path, Purpose::Open) == Result{Error::ReadFailed}, "missing file");
    Check(Read(fixture.directory / L"other.txt", Purpose::Open) == Result{Error::Extension},
          "extension checked before opening");
    fs::create_directory(path);
    Check(Read(path, Purpose::Open) == Result{Error::NotRegularFile}, "directory");
    fs::remove(path);

    const std::string sql = "SELECT '\xe6\x95\xb0\xf0\x9f\x9a\x80';\r\n-- x\n-- y\r";
    fixture.Write(sql);
    Check(Read(path, Purpose::Open) == Result{sql}, "Unicode path and unchanged newlines");
    fixture.Write("\xef\xbb\xbf\xef\xbb\xbf" + sql);
    Check(Read(path, Purpose::Run) == Result{"\xef\xbb\xbf" + sql}, "one leading BOM stripped");

    fixture.Write("");
    Check(Read(path, Purpose::Open) == Result{std::string{}}, "empty open");
    Check(Read(path, Purpose::Run) == Result{Error::EmptySql}, "empty run");
    fixture.Write("\xef\xbb\xbf");
    Check(Read(path, Purpose::Open) == Result{std::string{}}, "BOM-only open");
    fixture.Write(" \r\n\xc2\x85\xe3\x80\x80");
    Check(Read(path, Purpose::Run) == Result{Error::EmptySql}, "Unicode whitespace run");

    fixture.Write("\xed\xa0\x80");
    Check(Read(path, Purpose::Open) == Result{Error::Encoding}, "invalid UTF-8 surrogate");
    fixture.Write("\xff\xfe");
    Check(Read(path, Purpose::Open) == Result{Error::Encoding}, "UTF-16 BOM rejected");
    fixture.Write(std::string_view{"SELECT\0 1;", 10});
    Check(Read(path, Purpose::Open) == Result{Error::Encoding}, "embedded NUL rejected");

    const std::string body(limit - 3, 'x');
    fixture.Write("\xef\xbb\xbf" + body);
    Check(Read(path, Purpose::Open) == Result{body}, "exact raw byte limit includes BOM");
    fixture.Write("\xef\xbb\xbf" + body + 'x');
    Check(Read(path, Purpose::Open) == Result{Error::TooLarge}, "one byte above limit");

    std::stop_source stop;
    stop.request_stop();
    Check(Read(path, Purpose::Open, stop.get_token()) == Result{Error::Cancelled},
          "pre-cancelled read");

    for (const auto* bytes : {"SELECT 1;", "", "\xff"}) {
        fixture.Write(bytes);
        std::stop_source duringRead;
        stopAfterRead = &duringRead;
        const auto result = Read(path, Purpose::Open, duringRead.get_token());
        stopAfterRead = nullptr;
        Check(duringRead.stop_requested() && result == Result{Error::Cancelled},
              "cancellation after real ReadFile wins over its result");
        const HANDLE exclusive = CreateFileW(path.c_str(), GENERIC_READ, 0, nullptr,
                                             OPEN_EXISTING, 0, nullptr);
        if (exclusive != INVALID_HANDLE_VALUE) {
            CloseHandle(exclusive);
        }
        Check(exclusive != INVALID_HANDLE_VALUE, "cancelled read releases file handle");
    }

    for (const auto* external : {LR"(\\127.0.0.1\unused\fixture.sql)",
                                  LR"(\\?\UNC\127.0.0.1\unused\fixture.sql)",
                                  LR"(\\.\pipe\fixture.sql)", LR"(relative\fixture.sql)"}) {
        Check(Read(external, Purpose::Open) == Result{Error::NotRegularFile},
              "external or relative path rejected");
    }
    Check(Read(path.native() + L":stream.sql", Purpose::Open) == Result{Error::NotRegularFile},
          "alternate stream rejected");
    fixture.Write("SELECT 1;");
    Check(Read(L"\\\\?\\" + path.native(), Purpose::Open) == Result{"SELECT 1;"},
          "extended local drive path");
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    try {
        TestRead();
        // Optional local junction fixture created by the verification harness.
        if (argc == 3) {
            Check(Read(argv[1], Purpose::Open) == Result{Error::NotRegularFile},
                  "ancestor junction rejected");
            Check(Read(argv[2], Purpose::Open) == Result{Error::NotRegularFile},
                  "final junction rejected");
        }
    } catch (const std::exception&) {
        // Keep fixture paths and file contents out of diagnostics.
        std::cerr << "SQL file test failed after the last reported check\n";
        return 1;
    }
}
