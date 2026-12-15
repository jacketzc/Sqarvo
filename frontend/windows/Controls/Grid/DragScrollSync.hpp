#pragma once

namespace sqarvo::grid {

// A new pointer sample permits one request and one bounded correction.
class DragScrollSync {
public:
    constexpr void reset() noexcept { remaining_ = 2; pending_ = false; }
    constexpr void complete() noexcept { pending_ = false; }

    constexpr bool request() noexcept {
        if (pending_ || remaining_ == 0) return false;
        --remaining_;
        pending_ = true;
        return true;
    }

private:
    unsigned remaining_{};
    bool pending_{};
};

} // namespace sqarvo::grid
