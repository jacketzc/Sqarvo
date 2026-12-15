#pragma once

#include <windows.h>

#include <array>
#include <cstdint>
#include <filesystem>
#include <stdexcept>
#include <string_view>

namespace sqarvo::rpc {

enum class EndpointFailure { unavailable, unsafe_path, invalid_descriptor, wrong_instance, system, clock_anomaly };

class EndpointError final : public std::runtime_error {
public:
    explicit EndpointError(EndpointFailure reason, DWORD code = ERROR_SUCCESS);
    const EndpointFailure reason;
    const DWORD win32_code;
};

class VerifiedEndpoint final {
public:
    ~VerifiedEndpoint();
    VerifiedEndpoint(const VerifiedEndpoint&) = delete;
    VerifiedEndpoint& operator=(const VerifiedEndpoint&) = delete;

    std::uint16_t port() const noexcept { return port_; }
    std::string_view token() const noexcept { return {token_.data(), token_.size()}; }

private:
    friend VerifiedEndpoint read_endpoint(const std::filesystem::path&, std::wstring_view, HANDLE);
    VerifiedEndpoint(std::uint16_t port, std::wstring_view token);

    std::uint16_t port_;
    std::array<char, 64> token_;
};

// Worker-thread operation. Supply a fresh private directory reserved for this
// launch, a single endpoint filename, and the retained CreateProcessW handle
// (query and synchronize rights). Keep that handle alive throughout the call.
// Result verifies the publication, with the RPC handshake owned by the caller.
VerifiedEndpoint read_endpoint(const std::filesystem::path& launch_directory,
                               std::wstring_view endpoint_filename, HANDLE child_process);

} // namespace sqarvo::rpc
