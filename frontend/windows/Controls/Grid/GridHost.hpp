#pragma once

#include "../../Core/Grid/GridModel.hpp"

#include <functional>
#include <memory>
#include <winrt/Microsoft.UI.Xaml.h>

namespace sqarvo::grid {

// DIPs supplied by the host from one density in the shared metrics catalog.
struct GridMetrics {
    double row_height;
    double header_height;
    double minimum_width;
    double resize_hit;
    double font_size;
    double cell_padding;
};

struct GridColumn {
    winrt::hstring name;
    double width;
};

// UI-thread-owned, single-page host. Reads must be bounded, synchronous cache reads.
class GridHost {
public:
    using ReadCell = std::function<winrt::hstring(Address)>;

    GridHost(std::uint64_t page, std::uint32_t rows, std::vector<GridColumn> columns,
             GridMetrics metrics, std::size_t slot_limit, DraftBudget drafts, ReadCell read);
    ~GridHost();
    GridHost(const GridHost&) = delete;
    GridHost& operator=(const GridHost&) = delete;

    winrt::Microsoft::UI::Xaml::FrameworkElement element() const;
    void stage(Address cell, std::string_view text);
    void discard(Address cell);
    std::optional<Rect> selection() const;
    // Returns bounded, quoted TSV for the caller's clipboard policy.
    std::wstring copy_selection(std::size_t max_cells, std::size_t max_chars) const;
    void close();

private:
    struct State;
    std::shared_ptr<State> state_;
};

} // namespace sqarvo::grid
