#include "companion.hpp"
#include "endpoint.hpp"

#include <iostream>

using namespace sqarvo::rpc;
using namespace std::chrono_literals;

bool rejected_before_launch(CallOptions options, StartupFailure expected) {
    try {
        Companion companion({}, {}, "synthetic", options);
    } catch (const StartupError& error) {
        return error.reason == expected;
    }
    return false;
}

int wmain(int argc, wchar_t** argv) {
    if (argc != 3) return 1;
    try {
        std::stop_source stop;
        stop.request_stop();
        if (!rejected_before_launch({5s, stop.get_token()}, StartupFailure::cancelled) ||
            !rejected_before_launch({0ms}, StartupFailure::timed_out)) return 2;
        std::cout << "PASS pre-launch cancellation and deadline\n";

        // The existing Process fixture publishes only malformed synthetic data.
        try {
            Companion companion(argv[1], argv[2], "synthetic", {5s});
        } catch (const EndpointError& error) {
            if (error.reason != EndpointFailure::invalid_descriptor &&
                error.reason != EndpointFailure::unsafe_path) return 3;
            std::cout << "PASS synthetic publication rejected before RPC\n";
            return 0;
        }
        return 4;
    } catch (...) {
        std::cerr << "Unexpected companion test error\n";
        return 5;
    }
}
