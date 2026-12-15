#include "pch.h"
#include "MainWindow.xaml.h"
#include "MainWindow.xaml.g.hpp"
#include "MainWindow.g.cpp"

#include <microsoft.ui.xaml.window.h>
#include <winrt/Microsoft.UI.Xaml.Media.h>
#include <winrt/Microsoft.UI.Xaml.Input.h>
#include <winrt/Microsoft.UI.Dispatching.h>
#include <cmath>
#include <optional>

namespace winrt::Sqarvo::implementation
{
    namespace xaml = Microsoft::UI::Xaml;

    namespace
    {
        std::optional<COLORREF> OpaqueColor(xaml::Media::Brush const& brush)
        {
            if (auto solid = brush.try_as<xaml::Media::SolidColorBrush>())
            {
                const auto color = solid.Color();
                if (color.A == 255 && solid.Opacity() == 1)
                    return RGB(color.R, color.G, color.B);
            }
            return std::nullopt;
        }
    }

    MainWindow::MainWindow()
    {
        InitializeComponent();
        HWND parent{};
        check_hresult(get_strong().as<::IWindowNative>()->get_WindowHandle(&parent));
        editor_ = std::make_unique<::sqarvo::editor::ScintillaPane>(parent);

        const auto weak = get_weak();
        const auto viewport = EditorViewport();
        viewport.Loaded([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
            {
                if (const auto root = self->EditorViewport().XamlRoot())
                {
                    self->rootChanged_ = root.Changed(auto_revoke, [weak](auto const&, auto const&)
                    {
                        if (auto owner = weak.get())
                            owner->LayoutEditor();
                    });
                }
                self->ApplyEditorTheme();
                self->LayoutEditor();
            }
        });
        viewport.Unloaded([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
            {
                self->rootChanged_.revoke();
                if (self->editor_)
                    self->editor_->Layout({}, false);
            }
        });
        viewport.LayoutUpdated([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
                self->LayoutEditor();
        });
        viewport.ActualThemeChanged([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
                self->ApplyEditorTheme();
        });
        Activated([weak](auto const&, xaml::WindowActivatedEventArgs const& args)
        {
            if (auto self = weak.get())
            {
                self->active_ = args.WindowActivationState() != xaml::WindowActivationState::Deactivated;
                self->LayoutEditor();
            }
        });
        VisibilityChanged([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
                self->LayoutEditor();
        });
        Closed([weak](auto const&, auto const&)
        {
            if (auto self = weak.get())
            {
                self->rootChanged_.revoke();
                self->editor_.reset();
            }
        });
    }

    void MainWindow::LayoutEditor()
    {
        if (!editor_)
            return;
        const auto viewport = EditorViewport();
        const auto root = viewport.XamlRoot();
        const auto content = root ? root.Content() : nullptr;
        if (!content || !Visible() || !root.IsHostVisible() ||
            viewport.Visibility() != xaml::Visibility::Visible)
        {
            editor_->Layout({}, false);
            return;
        }

        const auto offset = viewport.TransformToVisual(content).TransformPoint({0, 0});
        const auto scale = root.RasterizationScale();
        const RECT bounds{
            std::lround(offset.X * scale), std::lround(offset.Y * scale),
            std::lround((offset.X + viewport.ActualWidth()) * scale),
            std::lround((offset.Y + viewport.ActualHeight()) * scale)
        };
        editor_->Layout(bounds, true);
        if (initialFocus_ && active_)
            initialFocus_ = !editor_->Focus();

        if (!active_ || focusRestoreQueued_ || !editor_->NeedsFocusRestore())
            return;

        // Let WinUI finish activation and its own focus routing first.
        focusRestoreQueued_ = DispatcherQueue().TryEnqueue(
            Microsoft::UI::Dispatching::DispatcherQueuePriority::Low, [weak = get_weak()]
            {
                if (auto self = weak.get())
                {
                    self->focusRestoreQueued_ = false;
                    if (!self->editor_ || !self->active_ || !self->editor_->NeedsFocusRestore())
                        return;

                    const auto viewport = self->EditorViewport();
                    if (const auto root = viewport.XamlRoot())
                    {
                        const auto focused = xaml::Input::FocusManager::GetFocusedElement(root);
                        self->editor_->RestoreFocus(focused && focused != root.Content() && focused != viewport);
                    }
                }
            });
    }

    void MainWindow::ApplyEditorTheme()
    {
        if (!editor_)
            return;
        const auto viewport = EditorViewport();
        const auto background = OpaqueColor(viewport.Background());
        const auto foreground = OpaqueColor(viewport.Foreground());
        const auto accent = OpaqueColor(viewport.BorderBrush());
        if (background && foreground && accent)
            editor_->SetColors(*background, *foreground, *accent);
        else
            editor_->ResetColors();
    }
}
