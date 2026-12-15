#pragma once

#include "endpoint.hpp"

namespace sqarvo::rpc::detail {

// Private implementation shared with the endpoint security tests.
// The caller holds the Win32 descriptor that owns the SID.
inline void require_owner(PSID owner, PSID current_user) {
    if (!owner || !EqualSid(owner, current_user)) {
        throw EndpointError(EndpointFailure::unsafe_path);
    }
}

} // namespace sqarvo::rpc::detail
