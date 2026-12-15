#include "pch.h"
#include "App.xaml.h"
#include "MainWindow.xaml.h"
#include "App.xaml.g.hpp"

#ifdef SQARVO_GRID_FIXTURE
#include "../Controls/Grid/GridFixture.hpp"
#include "WindowsResources.g.h"
#endif

namespace winrt::Sqarvo::implementation
{
    App::App()
    {
        InitializeComponent();
    }

    void App::OnLaunched(Microsoft::UI::Xaml::LaunchActivatedEventArgs const&)
    {
#ifdef SQARVO_GRID_FIXTURE
        using namespace ::sqarvo::resources;
        constexpr auto tier = static_cast<size_t>(Density::compact);
        const ::sqarvo::grid::GridMetrics gridMetrics{
            metrics::table_grid_row_height[tier], metrics::table_grid_header_height[tier],
            metrics::table_grid_column_min[tier], metrics::table_grid_resize_hit[tier],
            metrics::table_grid_font[tier], metrics::table_grid_cell_padding[tier]};
        auto fixture = std::make_shared<::sqarvo::grid::GridFixture>(
            gridMetrics, metrics::table_grid_column_max[tier]);
        m_window = Microsoft::UI::Xaml::Window{};
        m_window.Title(L"Sqarvo");
        m_window.Content(fixture->element());
        m_window.Closed([fixture](auto const&, auto const&) mutable { fixture.reset(); });
#else
        m_window = make<MainWindow>();
#endif
        m_window.Activate();
    }
}
