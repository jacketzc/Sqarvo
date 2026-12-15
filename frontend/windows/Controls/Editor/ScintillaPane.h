#pragma once
#include <windows.h>

namespace sqarvo::editor
{
    // Owns the child window and both DLL references on the window's UI thread.
    class ScintillaPane
    {
    public:
        explicit ScintillaPane(HWND parent);
        ~ScintillaPane();
        ScintillaPane(const ScintillaPane&) = delete;
        ScintillaPane& operator=(const ScintillaPane&) = delete;

        void Layout(RECT bounds, bool visible) noexcept;
        bool Focus() noexcept;
        bool NeedsFocusRestore() const noexcept;
        void RestoreFocus(bool xamlOwnsFocus) noexcept;
        void ResetColors() noexcept;
        void SetColors(COLORREF background, COLORREF foreground, COLORREF accent) noexcept;

    private:
        void Close() noexcept;
        void ApplyLayout() noexcept;
        static LRESULT CALLBACK ParentProc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR);
        LRESULT Send(UINT message, WPARAM first = 0, LPARAM second = 0) const noexcept;
        static LRESULT CALLBACK ChildProc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR);

        HWND parent_;
        HWND child_{};
        HMODULE scintilla_{};
        HMODULE lexilla_{};
        RECT requestedBounds_{};
        RECT bounds_{};
        bool visible_{};
        bool restoreFocus_{};
        bool focusedBeforeDeactivation_{};
    };
}
