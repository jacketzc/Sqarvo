#include "pch.h"
#include "GridHost.hpp"
#include "DragScrollSync.hpp"

#include <algorithm>
#include <cmath>
#include <stdexcept>
#include <utility>
#include <UIAutomationCore.h>
#include <UIAutomationCoreApi.h>
#include <winrt/Microsoft.UI.h>
#include <winrt/Microsoft.UI.Dispatching.h>
#include <winrt/Microsoft.UI.Input.h>
#include <winrt/Microsoft.UI.Xaml.Automation.h>
#include <winrt/Microsoft.UI.Xaml.Automation.Peers.h>
#include <winrt/Microsoft.UI.Xaml.Automation.Provider.h>
#include <winrt/Microsoft.UI.Xaml.Controls.Primitives.h>
#include <winrt/Microsoft.UI.Xaml.Input.h>
#include <winrt/Microsoft.UI.Xaml.Media.h>
#include <winrt/Windows.UI.Core.h>

namespace sqarvo::grid {
namespace {

using namespace winrt;
using namespace Microsoft::UI::Xaml;
using namespace Microsoft::UI::Xaml::Automation;
using namespace Microsoft::UI::Xaml::Controls;
using namespace Microsoft::UI::Xaml::Controls::Primitives;
using namespace Microsoft::UI::Xaml::Input;
using namespace Windows::Foundation;

void place(FrameworkElement const& element, double x, double y, double width, double height) {
    Canvas::SetLeft(element, x);
    Canvas::SetTop(element, y);
    element.Width(width);
    element.Height(height);
}

std::vector<double> widths(std::vector<GridColumn> const& columns) {
    std::vector<double> result;
    result.reserve(columns.size());
    for (auto const& column : columns) {
        result.push_back(column.width);
    }
    return result;
}

} // namespace

// ScrollViewer + Canvas and reusable native controls adapted from the WinUI PoC.
struct GridHost::State : std::enable_shared_from_this<State> {
    // The outer panel owns GridPattern. The native viewer and buttons keep
    // their Scroll and Toggle peers, including across slot rebindings.
    struct GridPeer : Peers::FrameworkElementAutomationPeerT<GridPeer, Provider::IGridProvider> {
        GridPeer(FrameworkElement const& owner, std::weak_ptr<State> host)
            : FrameworkElementAutomationPeerT(owner), state(std::move(host)) {}

        bool IsControlElementCore() const { return true; }
        Peers::AutomationControlType GetAutomationControlTypeCore() const {
            return Peers::AutomationControlType::DataGrid;
        }
        IInspectable GetPatternCore(Peers::PatternInterface pattern) const {
            if (pattern == Peers::PatternInterface::Grid) return *this;
            return FrameworkElementAutomationPeerT::GetPatternCore(pattern);
        }

        std::shared_ptr<State> mounted() const {
            auto host = state.lock();
            if (!host || host->closed || !host->root.IsLoaded()) {
                throw hresult_error{static_cast<HRESULT>(UIA_E_ELEMENTNOTAVAILABLE)};
            }
            return host;
        }

        int32_t RowCount() const { return static_cast<int32_t>(mounted()->rows); }
        int32_t ColumnCount() const { return static_cast<int32_t>(mounted()->columns.size()); }

        Provider::IRawElementProviderSimple GetItem(int32_t row, int32_t column) const {
            auto host = mounted();
            if (row < 0 || column < 0 || static_cast<uint32_t>(row) >= host->rows ||
                static_cast<size_t>(column) >= host->columns.size()) {
                throw hresult_invalid_argument{};
            }
            const Address target{host->page, static_cast<size_t>(row), static_cast<size_t>(column)};
            if (!host->limited && !host->painting && !host->resizing && host->model.visible().contains(target)) {
                for (auto const& cell : host->cells) {
                    if (cell.address != target || !cell.button || !cell.button.IsLoaded()) continue;
                    auto peer = Peers::FrameworkElementAutomationPeer::CreatePeerForElement(cell.button);
                    if (peer) return ProviderFromPeer(peer);
                    break;
                }
            }
            throw hresult_error{static_cast<HRESULT>(UIA_E_ELEMENTNOTAVAILABLE)};
        }

        std::weak_ptr<State> state;
    };

    struct GridRoot : GridT<GridRoot> {
        explicit GridRoot(std::weak_ptr<State> host) : state(std::move(host)) {}

        Peers::AutomationPeer OnCreateAutomationPeer() const {
            return make<GridPeer>(*this, state);
        }

        std::weak_ptr<State> state;
    };

    struct Cell {
        Border frame;
        ToggleButton button{nullptr};
        std::optional<Address> address;
    };

    std::uint64_t page;
    std::uint32_t rows;
    std::vector<GridColumn> columns;
    GridMetrics metrics;
    GridModel model;
    ReadCell read;
    Grid root{nullptr};
    ScrollViewer scroll;
    Canvas body;
    Canvas header;
    TextBlock viewport_limit;
    std::vector<Cell> cells;
    std::vector<Border> headers;
    std::vector<double> column_starts;
    Pointer pointer{nullptr};
    event_token view_changed{}, size_changed{}, pressed{}, moved{}, released{}, lost{}, canceled{};
    bool closed{};
    bool painting{};
    bool resizing{};
    bool limited{};
    double drag_origin{};
    DragScrollSync drag_sync;

    State(std::uint64_t page_id, std::uint32_t row_count, std::vector<GridColumn> schema,
          GridMetrics dimensions, std::size_t limit, DraftBudget drafts, ReadCell reader)
        : page(page_id), rows(row_count), columns(std::move(schema)), metrics(dimensions),
          model(page, rows, widths(columns), metrics.row_height, metrics.minimum_width, limit, drafts),
          read(std::move(reader)) {
        if (!read || !std::isfinite(metrics.header_height) || metrics.header_height <= 0 ||
            !std::isfinite(metrics.resize_hit) || metrics.resize_hit <= 0 ||
            !std::isfinite(metrics.font_size) || metrics.font_size <= 0 ||
            !std::isfinite(metrics.cell_padding) || metrics.cell_padding < 0) {
            throw std::invalid_argument("invalid grid metrics or reader");
        }
    }

    void mount() {
        if (!std::in_range<int32_t>(rows) || !std::in_range<int32_t>(columns.size())) {
            throw std::out_of_range("grid dimensions exceed UI Automation limits");
        }
        root = make<GridRoot>(weak_from_this());
        AutomationProperties::SetAutomationId(root, L"data_page.grid.provider");
        AutomationProperties::SetName(root, L"\u6570\u636e\u7f51\u683c");
        RowDefinition top;
        top.Height({metrics.header_height, GridUnitType::Pixel});
        root.RowDefinitions().Append(top);
        root.RowDefinitions().Append(RowDefinition{});
        root.Children().Append(header);
        root.Children().Append(scroll);
        Grid::SetRow(scroll, 1);
        viewport_limit.Text(L"Grid viewport exceeds the cell limit. Reduce the viewport size.");
        AutomationProperties::SetAutomationId(viewport_limit, L"data_page.grid.viewport_limit");
        viewport_limit.IsHitTestVisible(false);
        viewport_limit.Visibility(Visibility::Collapsed);
        root.Children().Append(viewport_limit);
        Grid::SetRow(viewport_limit, 1);
        scroll.HorizontalScrollMode(ScrollMode::Enabled);
        scroll.HorizontalScrollBarVisibility(ScrollBarVisibility::Auto);
        scroll.VerticalScrollMode(ScrollMode::Enabled);
        scroll.VerticalScrollBarVisibility(ScrollBarVisibility::Auto);
        scroll.ZoomMode(ZoomMode::Disabled);
        AutomationProperties::SetAutomationId(scroll, L"data_page.grid");
        AutomationProperties::SetName(scroll, L"\u6570\u636e\u7f51\u683c");
        scroll.Content(body);
        body.Height(rows * metrics.row_height);
        update_extent();

        auto weak = weak_from_this();
        view_changed = scroll.ViewChanged([weak](auto const&, ScrollViewerViewChangedEventArgs const& args) {
            if (auto self = weak.lock()) {
                if (!args.IsIntermediate()) self->schedule_drag_correction(self->drag_sync.sample());
                self->refresh();
            }
        });
        size_changed = scroll.SizeChanged([weak](auto const&, auto const&) {
            if (auto self = weak.lock()) self->refresh();
        });
        pressed = header.PointerPressed([weak](auto const&, PointerRoutedEventArgs const& args) {
            if (auto self = weak.lock()) self->start_drag(args);
        });
        moved = header.PointerMoved([weak](auto const&, PointerRoutedEventArgs const& args) {
            if (auto self = weak.lock()) self->move_drag(args);
        });
        auto finish = [weak](auto const&, PointerRoutedEventArgs const& args) {
            if (auto self = weak.lock(); self && self->pointer &&
                self->pointer.PointerId() == args.Pointer().PointerId()) {
                args.Handled(true);
                self->finish_drag();
            }
        };
        released = header.PointerReleased(finish);
        lost = header.PointerCaptureLost(finish);
        canceled = header.PointerCanceled(finish);
    }

    void update_extent() {
        double width = 0;
        column_starts.resize(columns.size());
        for (std::size_t col = 0; col < columns.size(); ++col) {
            column_starts[col] = width;
            width += model.column_width(col);
        }
        body.Width(width);
    }

    void start_drag(PointerRoutedEventArgs const& args) {
        auto point = args.GetCurrentPoint(header);
        if (pointer || limited || !point.Properties().IsLeftButtonPressed()) return;
        const double x = point.Position().X;
        const auto visible = model.visible();
        for (auto col = visible.column_begin; col < visible.column_end; ++col) {
            const auto edge = model.column_edge(col);
            if (x >= edge - metrics.resize_hit && x <= edge && header.CapturePointer(args.Pointer())) {
                pointer = args.Pointer();
                drag_origin = scroll.HorizontalOffset();
                model.begin_column_drag(col, x);
                args.Handled(true);
                return;
            }
        }
    }

    void move_drag(PointerRoutedEventArgs const& args) {
        if (!pointer || args.Pointer().PointerId() != pointer.PointerId()) return;
        args.Handled(true);
        try {
            model.update_column_drag(args.GetCurrentPoint(header).Position().X);
            // Synchronize the extent and offset before consuming scroll feedback.
            resizing = true;
            struct Reset { bool& flag; ~Reset() { flag = false; } } reset{resizing};
            update_extent();
            scroll.UpdateLayout();
            drag_sync.reset();
            sync_drag_offset();
            render();
        } catch (const std::length_error&) {
            // Core rejected this width because it would exceed the viewport budget.
        }
    }

    void finish_drag() {
        if (!pointer) return;
        auto captured = std::exchange(pointer, nullptr);
        model.end_column_drag();
        drag_sync.cancel();
        header.ReleasePointerCapture(captured);
        refresh();
    }

    hstring value(Address address) const {
        if (auto draft = model.draft(address)) return to_hstring(*draft);
        return read(address);
    }

    void schedule_drag_correction(DragScrollSync::Sample sample) {
        auto continuation = drag_sync.complete(sample);
        if (!continuation) return;
        // ViewChanged may run inside ChangeView while resizing suppresses refresh.
        // Re-read both offsets on the UI queue rather than replaying an old target.
        root.DispatcherQueue().TryEnqueue([weak = weak_from_this(), token = *continuation] {
            if (auto self = weak.lock(); self && self->pointer && self->drag_sync.can_resume(token)) {
                self->refresh();
            }
        });
    }
    void sync_drag_offset() {
        // Captured header input owns the horizontal drag target. ScrollViewer
        // offsets during capture are extent/layout feedback, even on later turns.
        const auto offset = model.column_width(0) - model.column_edge(0);
        if (drag_sync.request(std::abs(offset - scroll.HorizontalOffset()) > 0.01)) {
            const auto sample = drag_sync.sample();
            if (!scroll.ChangeView(offset, nullptr, nullptr, true)) schedule_drag_correction(sample);
        }
    }

    void refresh() {
        if (closed || painting || resizing) return;
        try {
            model.layout({pointer ? drag_origin : scroll.HorizontalOffset(), scroll.VerticalOffset(),
                          scroll.ViewportWidth(), scroll.ViewportHeight()});
            limited = false;
        } catch (const std::length_error&) {
            limited = true;
        }
        if (pointer && !limited) {
            resizing = true;
            struct Reset { bool& flag; ~Reset() { flag = false; } } reset{resizing};
            sync_drag_offset();
        }
        render();
    }

    void bind_cell(std::size_t index, std::optional<Address> next) {
        auto& cell = cells[index];
        if (cell.address == next) return;

        if (cell.button) {
            // Pressed covers native keyboard activation; capture also covers a
            // pointer dragged outside the button before release.
            auto captures = cell.button.PointerCaptures();
            const bool active = cell.button.IsPressed() || (captures && captures.Size() != 0);
            cell.address.reset();
            if (cell.button.FocusState() != FocusState::Unfocused) {
                scroll.Focus(FocusState::Programmatic);
            }
            if (active || closed) {
                cell.button.IsEnabled(false);
                cell.frame.Child(nullptr);
                cell.button = nullptr;
            }
        }

        if (next && !cell.button) {
            ToggleButton button;
            button.FontSize(metrics.font_size);
            button.Padding({metrics.cell_padding, 0, metrics.cell_padding, 0});
            button.MinWidth(0);
            button.MinHeight(0);
            button.HorizontalAlignment(HorizontalAlignment::Stretch);
            button.VerticalAlignment(VerticalAlignment::Stretch);
            button.HorizontalContentAlignment(HorizontalAlignment::Left);
            auto change = [weak = weak_from_this(), index](IInspectable const& sender, auto const&) {
                auto self = weak.lock();
                if (!self || self->closed || self->painting) return;
                auto const& current = self->cells[index];
                if (!current.address || current.button != sender.as<ToggleButton>()) return;

                using Microsoft::UI::Input::InputKeyboardSource;
                using Windows::System::VirtualKey;
                using Windows::UI::Core::CoreVirtualKeyStates;
                auto shift = InputKeyboardSource::GetKeyStateForCurrentThread(VirtualKey::Shift);
                self->model.select(*current.address,
                    (shift & CoreVirtualKeyStates::Down) == CoreVirtualKeyStates::Down);
                self->render();
            };
            button.Checked(change);
            button.Unchecked(change);
            cell.button = button;
            cell.frame.Child(button);
        }
        cell.address = next;
        if (cell.button) cell.button.IsEnabled(next.has_value());
    }

    void render() {
        if (painting || closed) return;
        painting = true;
        struct Reset { bool& flag; ~Reset() { flag = false; } } reset{painting};

        Media::RectangleGeometry clip;
        clip.Rect({0, 0, static_cast<float>(scroll.ViewportWidth()),
                        static_cast<float>(metrics.header_height)});
        header.Clip(clip);

        const auto visible = limited ? Rect{} : model.visible();
        const auto count = visible.column_end - visible.column_begin;
        while (headers.size() < count) {
            auto& frame = headers.emplace_back();
            TextBlock label;
            label.FontSize(metrics.font_size);
            label.Padding({metrics.cell_padding, 0, metrics.cell_padding, 0});
            label.TextTrimming(TextTrimming::CharacterEllipsis);
            frame.Background(Media::SolidColorBrush{Microsoft::UI::Colors::Transparent()});
            frame.Child(label);
            header.Children().Append(frame);
        }
        for (std::size_t index = 0; index < headers.size(); ++index) {
            auto const& frame = headers[index];
            frame.Visibility(index < count ? Visibility::Visible : Visibility::Collapsed);
            if (index >= count) continue;
            auto col = visible.column_begin + index;
            auto label = frame.Child().as<TextBlock>();
            label.Text(columns[col].name);
            AutomationProperties::SetName(label, columns[col].name);
            AutomationProperties::SetAutomationId(label, hstring{L"data_page.grid.header." + std::to_wstring(col)});
            const auto width = model.column_width(col);
            place(frame, model.column_edge(col) - width, 0, width, metrics.header_height);
        }

        viewport_limit.Visibility(limited ? Visibility::Visible : Visibility::Collapsed);
        auto slots = model.slots();
        while (cells.size() < slots.size()) {
            body.Children().Append(cells.emplace_back().frame);
        }
        for (std::size_t index = 0; index < cells.size(); ++index) {
            auto& cell = cells[index];
            auto next = !limited && index < slots.size() ? slots[index] : std::nullopt;
            bind_cell(index, next);
            auto& [frame, button, bound] = cell;
            frame.Visibility(bound ? Visibility::Visible : Visibility::Collapsed);
            if (!bound) {
                if (button) {
                    button.Content(nullptr);
                    AutomationProperties::SetName(button, L"");
                    AutomationProperties::SetAutomationId(button, L"");
                    button.IsChecked(false);
                }
                continue;
            }
            const auto row = bound->row;
            const auto col = bound->column;
            auto label = value(*bound);
            button.Content(box_value(label));
            AutomationProperties::SetName(button, label);
            AutomationProperties::SetAutomationId(button,
                hstring{L"data_page.grid.cell." + std::to_wstring(row) + L"." + std::to_wstring(col)});
            button.IsChecked(model.selected(*bound));
            const auto width = model.column_width(col);
            place(frame, column_starts[col],
                  row * metrics.row_height, width, metrics.row_height);
        }
    }

    void close() {
        if (closed) return;
        closed = true;
        finish_drag();
        header.PointerPressed(pressed);
        header.PointerMoved(moved);
        header.PointerReleased(released);
        header.PointerCaptureLost(lost);
        header.PointerCanceled(canceled);
        scroll.ViewChanged(view_changed);
        scroll.SizeChanged(size_changed);
        for (std::size_t index = 0; index < cells.size(); ++index) bind_cell(index, std::nullopt);
        body.Children().Clear();
        header.Children().Clear();
        scroll.Content(nullptr);
        root.Children().Clear();
        cells.clear();
        headers.clear();
        columns.clear();
        column_starts.clear();
        read = {};
        model.release();
    }
};

GridHost::GridHost(std::uint64_t page, std::uint32_t rows, std::vector<GridColumn> columns,
                   GridMetrics metrics, std::size_t slot_limit, DraftBudget drafts, ReadCell read)
    : state_(std::make_shared<State>(page, rows, std::move(columns), metrics, slot_limit, drafts, std::move(read))) {
    state_->mount();
}

GridHost::~GridHost() {
    close();
}

FrameworkElement GridHost::element() const {
    return state_->root;
}

void GridHost::stage(Address cell, std::string_view text) {
    if (state_->closed) throw std::logic_error("grid is closed");
    state_->model.set_draft(cell, text);
    state_->render();
}

void GridHost::discard(Address cell) {
    state_->model.erase_draft(cell);
    state_->render();
}

std::optional<Rect> GridHost::selection() const {
    return state_->model.selection();
}

std::wstring GridHost::copy_selection(std::size_t max_cells, std::size_t max_chars) const {
    const auto range = selection();
    if (!range) return {};
    const auto columns = range->column_end - range->column_begin;
    if (range->row_end - range->row_begin > max_cells / columns) {
        throw std::length_error("grid copy cell budget exceeded");
    }
    std::wstring result;
    auto append = [&](wchar_t ch) {
        if (result.size() == max_chars) throw std::length_error("grid copy text budget exceeded");
        result.push_back(ch);
    };
    for (auto row = range->row_begin; row < range->row_end; ++row) {
        if (row != range->row_begin) append(L'\n');
        for (auto col = range->column_begin; col < range->column_end; ++col) {
            if (col != range->column_begin) append(L'\t');
            auto text = state_->value({state_->page, row, col});
            bool quote = std::wstring_view{text}.find_first_of(L"\t\r\n\"") != std::wstring_view::npos;
            if (quote) append(L'"');
            for (auto ch : text) {
                if (ch == L'"') append(L'"');
                append(ch);
            }
            if (quote) append(L'"');
        }
    }
    return result;
}

void GridHost::close() {
    state_->close();
}

} // namespace sqarvo::grid
