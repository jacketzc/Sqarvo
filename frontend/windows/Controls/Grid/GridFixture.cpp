#include "pch.h"
#include "GridFixture.hpp"

#include <algorithm>
#include <chrono>
#include <winrt/Microsoft.UI.Xaml.Automation.h>
#include <winrt/Microsoft.UI.Xaml.Controls.Primitives.h>

namespace sqarvo::grid {
namespace {
using namespace winrt;
using namespace Microsoft::UI::Xaml;
using namespace Microsoft::UI::Xaml::Automation;
using namespace Microsoft::UI::Xaml::Controls;

constexpr auto alive = [](auto const& ref) { return static_cast<bool>(ref.get()); };
}

struct GridFixture::State {
    GridMetrics metrics;
    double width;
    Grid root;
    Grid mount;
    StackPanel actions;
    TextBlock status;
    std::uint64_t page{};
    std::unique_ptr<GridHost> host;
    Button close_button{nullptr};
    DispatcherTimer release_timer;
    weak_ref<Grid> old_root;
    weak_ref<ScrollViewer> old_scroll;
    std::vector<weak_ref<TextBlock>> old_headers;
    std::vector<weak_ref<Primitives::ToggleButton>> old_cells;
    unsigned polls{};

    State(GridMetrics m, double w) : metrics(m), width(w) {}

    void unmount() {
        release_timer.Stop();
        if (host) host->close();
        mount.Children().Clear();
        host.reset();
        status.Text(L"");
    }

    // Inspect the host's own panels before close() detaches their children.
    // Include inactive pool slots without walking control templates or retaining peers.
    bool track_controls() {
        auto grid = host->element().as<Grid>();
        old_root = make_weak(grid);
        old_scroll = {};
        old_headers.clear();
        old_cells.clear();
        for (auto const& child : grid.Children()) {
            if (auto scroll = child.try_as<ScrollViewer>()) {
                old_scroll = make_weak(scroll);
                for (auto const& frame : scroll.Content().as<Canvas>().Children()) {
                    if (auto button = frame.as<Border>().Child().try_as<Primitives::ToggleButton>()) {
                        old_cells.push_back(make_weak(button));
                    }
                }
            } else if (auto header = child.try_as<Canvas>()) {
                for (auto const& frame : header.Children()) {
                    old_headers.push_back(make_weak(frame.as<Border>().Child().as<TextBlock>()));
                }
            }
        }
        return alive(old_root) && alive(old_scroll) && !old_headers.empty() && !old_cells.empty() &&
               std::all_of(old_headers.begin(), old_headers.end(), alive) &&
               std::all_of(old_cells.begin(), old_cells.end(), alive);
    }

    void report_release() {
        if (!release_timer.IsEnabled()) return;
        const auto roots = alive(old_root);
        const auto viewers = alive(old_scroll);
        const auto labels = std::count_if(old_headers.begin(), old_headers.end(), alive);
        const auto buttons = std::count_if(old_cells.begin(), old_cells.end(), alive);
        AutomationProperties::SetItemStatus(close_button, hstring{
            L"page=" + std::to_wstring(page) +
            L" root=" + std::to_wstring(roots) + L"/1 scroll=" + std::to_wstring(viewers) +
            L"/1 headers=" + std::to_wstring(labels) + L"/" + std::to_wstring(old_headers.size()) +
            L" cells=" + std::to_wstring(buttons) + L"/" + std::to_wstring(old_cells.size())});
        if ((!roots && !viewers && !labels && !buttons) || ++polls >= 80) {
            release_timer.Stop();
            old_root = {};
            old_scroll = {};
            old_headers.clear();
            old_cells.clear();
        }
    }

    void open(std::uint32_t rows, std::size_t columns, std::size_t slots = 8192) {
        unmount();
        std::vector<GridColumn> schema;
        for (std::size_t col = 0; col < columns; ++col) {
            schema.push_back({hstring{L"Column " + std::to_wstring(col)}, width});
        }
        host = std::make_unique<GridHost>(++page, rows, std::move(schema), metrics,
            slots, DraftBudget{16, 4096}, [](Address address) {
                return hstring{L"R" + std::to_wstring(address.row) + L"C" + std::to_wstring(address.column)};
            });
        mount.Children().Append(host->element());
    }
};

GridFixture::GridFixture(GridMetrics metrics, double column_width)
    : state_(std::make_shared<State>(metrics, column_width)) {
    auto& s = *state_;
    RowDefinition toolbar;
    toolbar.Height({0, GridUnitType::Auto});
    s.root.RowDefinitions().Append(toolbar);
    s.root.RowDefinitions().Append(RowDefinition{});
    s.actions.Orientation(Orientation::Horizontal);
    s.root.Children().Append(s.actions);
    Grid::SetRow(s.mount, 1);
    s.root.Children().Append(s.mount);

    auto button = [&](hstring id, hstring name, auto action) {
        Button control;
        control.Content(box_value(name));
        AutomationProperties::SetAutomationId(control, id);
        control.Click([weak = std::weak_ptr{state_}, action](auto const&, auto const&) {
            if (auto state = weak.lock()) action(*state);
        });
        s.actions.Children().Append(control);
        return control;
    };
    constexpr std::pair<std::uint32_t, std::size_t> cases[]{
        {1000, 20}, {100000, 30}, {1000000, 20}, {10000, 200}
    };
    for (auto [rows, columns] : cases) {
        button(hstring{L"grid-fixture.open." + std::to_wstring(rows) + L"." + std::to_wstring(columns)},
               hstring{std::to_wstring(rows) + L"x" + std::to_wstring(columns)},
               [rows, columns](State& state) { state.open(rows, columns); });
    }
    button(L"grid-fixture.limit", L"Limit", [](State& state) { state.open(100, 20, 4); });
    button(L"grid-fixture.fit", L"Fit", [](State& state) {
        if (!state.host) return;
        auto grid = state.host->element();
        grid.Width(state.width);
        grid.Height(state.metrics.header_height + 2 * state.metrics.row_height);
        grid.HorizontalAlignment(HorizontalAlignment::Left);
        grid.VerticalAlignment(VerticalAlignment::Top);
    });
    s.release_timer.Interval(std::chrono::milliseconds{50});
    s.release_timer.Tick([weak = std::weak_ptr{state_}](auto const&, auto const&) {
        if (auto state = weak.lock()) state->report_release();
    });
    s.close_button = button(L"grid-fixture.close", L"Close grid", [](State& state) {
        if (!state.host) return;
        const bool tracked = state.track_controls();
        state.unmount();
        if (!tracked) {
            AutomationProperties::SetItemStatus(state.close_button, L"Missing live grid controls before close");
            return;
        }
        state.polls = 0;
        state.release_timer.Start();
    });
    button(L"grid-fixture.draft", L"Stage draft", [](State& state) {
        if (state.host) state.host->stage({state.page, 0, 0}, "draft");
    });
    button(L"grid-fixture.copy", L"Read TSV", [](State& state) {
        if (state.host) state.status.Text(hstring{state.host->copy_selection(4096, 4096)});
    });
    AutomationProperties::SetAutomationId(s.status, L"grid-fixture.tsv");
    s.actions.Children().Append(s.status);
}

GridFixture::~GridFixture() {
    state_->unmount();
}

FrameworkElement GridFixture::element() const {
    return state_->root;
}

} // namespace sqarvo::grid
