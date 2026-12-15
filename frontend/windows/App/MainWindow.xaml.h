#pragma once
#include "MainWindow.g.h"
#include "../Controls/Editor/ScintillaPane.h"
#include <memory>

namespace winrt::Sqarvo::implementation
{
    struct MainWindow : MainWindowT<MainWindow>
    {
        MainWindow();

    private:
        void LayoutEditor();
        void ApplyEditorTheme();

        std::unique_ptr<::sqarvo::editor::ScintillaPane> editor_;
        Microsoft::UI::Xaml::XamlRoot::Changed_revoker rootChanged_;
        bool active_{};
        bool initialFocus_{true};
        bool focusRestoreQueued_{};
    };
}

namespace winrt::Sqarvo::factory_implementation
{
    struct MainWindow : MainWindowT<MainWindow, implementation::MainWindow> {};
}
