#pragma once

#include <cstdint>
#include <optional>

namespace sqarvo::grid {

// One request and one correction per pointer sample.
class DragScrollSync {
public:
    using Sample = std::uint64_t;

    constexpr void reset() noexcept { ++sample_; remaining_ = 2; pending_ = false; }
    constexpr void cancel() noexcept { ++sample_; remaining_ = 0; pending_ = false; }
    constexpr Sample sample() const noexcept { return sample_; }

    constexpr bool request(bool offset_differs) noexcept {
        if (!offset_differs || pending_ || remaining_ == 0) return false;
        --remaining_;
        pending_ = true;
        return true;
    }

    // A rejection or terminal notification hands off at most one continuation.
    constexpr std::optional<Sample> complete(Sample sample) noexcept {
        if (sample != sample_ || !pending_) return std::nullopt;
        pending_ = false;
        if (remaining_ == 0) return std::nullopt;
        return sample_;
    }

    constexpr bool can_resume(Sample sample) const noexcept {
        return sample == sample_ && !pending_ && remaining_ != 0;
    }

private:
    Sample sample_{};
    unsigned remaining_{};
    bool pending_{};
};

} // namespace sqarvo::grid
