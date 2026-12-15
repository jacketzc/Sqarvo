#pragma once

#include <compare>
#include <cstddef>
#include <cstdint>
#include <map>
#include <optional>
#include <span>
#include <string>
#include <string_view>
#include <vector>

namespace sqarvo::grid {

struct Address {
    std::uint64_t page;
    std::size_t row;
    std::size_t column;
    auto operator<=>(const Address&) const = default;
};

struct Rect {
    std::size_t row_begin{}, row_end{}, column_begin{}, column_end{}; // Half-open.
    bool contains(Address cell) const noexcept;
};

struct Viewport {
    double x{}, y{}, width{}, height{}; // Content offsets and body size in DIPs.
};

struct DraftBudget {
    std::size_t entries;
    std::size_t bytes;
};

// One ordered page/result snapshot. The owner supplies a fresh page ID when
// row/column ordering or identity changes, and owns any database identity mapping.
class GridModel {
public:
    GridModel(std::uint64_t page, std::uint32_t rows, std::vector<double> widths,
              double row_height, double minimum_width, std::size_t slot_limit, DraftBudget draft_budget);
    GridModel(const GridModel&) = delete;
    GridModel& operator=(const GridModel&) = delete;

    // An unbound slot may be reused. A retained address keeps its slot index.
    // Returned spans expire at the next layout change or release.
    void layout(Viewport viewport);
    Rect visible() const noexcept { return visible_; }
    std::span<const std::optional<Address>> slots() const noexcept { return slots_; }

    // Edge positions are relative to the data viewport (exclude header/gutter
    // offsets in the host). Begin on pointer-down and end on release/capture loss.
    double column_edge(std::size_t column) const;
    void begin_column_drag(std::size_t column, double pointer_x);
    void update_column_drag(double pointer_x);
    void end_column_drag() noexcept;
    double column_width(std::size_t column) const { return widths_.at(column); }

    void select(Address cell, bool extend);
    void clear_selection() noexcept;
    std::optional<Address> focus() const noexcept { return focus_; }
    bool selected(Address cell) const noexcept;
    std::optional<Rect> selection() const noexcept;

    // Sparse display draft only. The caller owns typed edits and write policy.
    // Counts entries and stored text bytes. Rejection leaves existing drafts intact.
    void set_draft(Address cell, std::string_view text);
    const std::string* draft(Address cell) const;
    void erase_draft(Address cell);

    // Terminal page close. The owner resolves any dirty-page guard first.
    void release() noexcept;

private:
    struct ColumnDrag {
        std::size_t column;
        double initial_pointer;
        double initial_width;
        double target_x;
        double scroll_delta{};
    };

    void validate(Address cell) const;
    void bind_viewport(Viewport viewport);

    std::uint64_t page_;
    std::uint32_t rows_;
    std::vector<double> widths_;
    std::vector<double> edges_;
    double row_height_;
    double minimum_width_;
    std::size_t slot_limit_;
    DraftBudget draft_budget_;
    std::size_t draft_bytes_{};
    std::optional<ColumnDrag> drag_;
    Viewport viewport_;
    Rect visible_;
    std::vector<std::optional<Address>> slots_;
    std::optional<Address> anchor_, focus_;
    std::map<Address, std::string> drafts_;
};

} // namespace sqarvo::grid
