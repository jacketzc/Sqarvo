#pragma once

#include "GridHost.hpp"

namespace sqarvo::grid {

// Independent acceptance configuration only. Own on the UI thread.
class GridFixture {
public:
    GridFixture(GridMetrics metrics, double column_width);
    ~GridFixture();
    GridFixture(const GridFixture&) = delete;
    GridFixture& operator=(const GridFixture&) = delete;

    winrt::Microsoft::UI::Xaml::FrameworkElement element() const;

private:
    struct State;
    std::shared_ptr<State> state_;
};

} // namespace sqarvo::grid
