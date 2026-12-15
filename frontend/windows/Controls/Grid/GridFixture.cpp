#include "pch.h"
#include "GridFixture.hpp"

#include <winrt/Microsoft.UI.Xaml.Automation.h>
#include <winrt/Microsoft.UI.Xaml.Controls.Primitives.h>

namespace sqarvo::grid {
namespace {
using namespace winrt;
using namespace Microsoft::UI::Xaml;
using namespace Microsoft::UI::Xaml::Automation;
using namespace Microsoft::UI::Xaml::Controls;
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

    State(GridMetrics m, double w) : metrics(m), width(w) {}

    void unmount() {
        if (host) host->close();
        mount.Children().Clear();
        host.reset();
        status.Text(L"");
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
    button(L"grid-fixture.close", L"Close grid", [](State& state) { state.unmount(); });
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
