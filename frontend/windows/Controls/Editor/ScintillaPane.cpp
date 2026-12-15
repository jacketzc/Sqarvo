#include "ScintillaPane.h"

#include <CommCtrl.h>
#include <ole2.h>
#include <UIAutomation.h>
#include <wrl/implements.h>
#include <Scintilla.h>
#include <SciLexer.h>
#include <ILexer.h>
#include <Lexilla.h>
#include <filesystem>
#include <memory>
#include <system_error>

namespace sqarvo::editor
{
    namespace
    {
        constexpr auto editorName = L"SQL 编辑器";

        [[noreturn]] void Fail(DWORD error, const char* operation)
        {
            throw std::system_error(static_cast<int>(error), std::system_category(), operation);
        }

        HMODULE LoadPrivate(const std::filesystem::path& path)
        {
            auto module = LoadLibraryExW(path.c_str(), nullptr,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
            if (!module)
                Fail(GetLastError(), "Load editor DLL");
            return module;
        }

        // The HWND host provider supplies navigation and focus. This provider
        // adds the editor's name and role, independently of the buffer text.
        class EditorProvider final : public Microsoft::WRL::RuntimeClass<
            Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
            IRawElementProviderSimple>
        {
        public:
            explicit EditorProvider(HWND child) : child_(child) {}

            HRESULT STDMETHODCALLTYPE get_ProviderOptions(ProviderOptions* result) override
            {
                *result = ProviderOptions_ServerSideProvider;
                return S_OK;
            }

            HRESULT STDMETHODCALLTYPE GetPatternProvider(PATTERNID, IUnknown** result) override
            {
                *result = nullptr;
                return S_OK;
            }

            HRESULT STDMETHODCALLTYPE GetPropertyValue(PROPERTYID property, VARIANT* result) override
            {
                VariantInit(result);
                switch (property)
                {
                case UIA_NamePropertyId:
                    result->bstrVal = SysAllocString(editorName);
                    if (!result->bstrVal)
                        return E_OUTOFMEMORY;
                    result->vt = VT_BSTR;
                    break;
                case UIA_ControlTypePropertyId:
                    result->vt = VT_I4;
                    result->lVal = UIA_EditControlTypeId;
                    break;
                case UIA_IsKeyboardFocusablePropertyId:
                case UIA_IsControlElementPropertyId:
                case UIA_IsContentElementPropertyId:
                    result->vt = VT_BOOL;
                    result->boolVal = VARIANT_TRUE;
                    break;
                }
                return S_OK;
            }

            HRESULT STDMETHODCALLTYPE get_HostRawElementProvider(IRawElementProviderSimple** result) override
            {
                return UiaHostProviderFromHwnd(child_, result);
            }

        private:
            HWND child_;
        };

        // One instance per child. Disconnect cached UIA references before the
        // HWND can be reused. The subclass owns this reference.
        struct ChildState
        {
            ScintillaPane* pane;
            Microsoft::WRL::ComPtr<EditorProvider> provider;
        };
    }

    ScintillaPane::ScintillaPane(HWND parent) : parent_(parent)
    {
        try
        {
            wchar_t binary[32768];
            const DWORD length = GetModuleFileNameW(nullptr, binary, static_cast<DWORD>(std::size(binary)));
            if (!length || length == std::size(binary))
                Fail(GetLastError(), "Locate application directory");
            const auto directory = std::filesystem::path(binary).parent_path();
            scintilla_ = LoadPrivate(directory / L"Scintilla.dll");
            lexilla_ = LoadPrivate(directory / L"lexilla.dll");

            child_ = CreateWindowExW(0, L"Scintilla", L"", WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS,
                0, 0, 0, 0, parent_, nullptr, GetModuleHandleW(nullptr), nullptr);
            if (!child_)
                Fail(GetLastError(), "Create editor HWND");

            auto state = std::make_unique<ChildState>();
            state->pane = this;
            state->provider = Microsoft::WRL::Make<EditorProvider>(child_);
            if (!state->provider || !SetWindowSubclass(child_, ChildProc, 1,
                reinterpret_cast<DWORD_PTR>(state.get())))
                Fail(ERROR_CANNOT_MAKE, "Install editor window subclass");
            state.release();
            if (!SetWindowSubclass(parent_, ParentProc, reinterpret_cast<UINT_PTR>(this),
                reinterpret_cast<DWORD_PTR>(this)))
                Fail(ERROR_CANNOT_MAKE, "Install editor parent subclass");

            // GetProcAddress returns a generic function pointer. Lexilla.h
            // supplies the exact exported signature and calling convention.
#pragma warning(suppress: 4191)
            const auto createLexer = reinterpret_cast<Lexilla::CreateLexerFn>(
                GetProcAddress(lexilla_, LEXILLA_CREATELEXER));
            auto lexer = createLexer ? createLexer("sql") : nullptr;
            if (!lexer)
                Fail(ERROR_PROC_NOT_FOUND, "Create Lexilla SQL lexer");

            Send(SCI_SETCODEPAGE, SC_CP_UTF8);
            Send(SCI_SETILEXER, 0, reinterpret_cast<LPARAM>(lexer)); // transfers ownership
            Send(SCI_SETKEYWORDS, 0, reinterpret_cast<LPARAM>(
                "all alter and as asc begin between by case commit create cross delete desc distinct "
                "drop else end exists false from full group having in inner insert into is join left "
                "like limit not null offset on or order outer right rollback select set table then "
                "true union update values view when where with"));
            Send(SCI_SETTABWIDTH, 4);
            Send(SCI_SETUSETABS, 0);
            ResetColors();
            Send(SCI_SETMARGINWIDTHN, 1, 0);
        }
        catch (...)
        {
            Close();
            throw;
        }
    }

    void ScintillaPane::ResetColors() noexcept
    {
        Send(SCI_STYLERESETDEFAULT);
        Send(SCI_RESETELEMENTCOLOUR, SC_ELEMENT_CARET);
        Send(SCI_STYLESETFONT, STYLE_DEFAULT, reinterpret_cast<LPARAM>("Consolas"));
        // Shared DIPs -> Scintilla hundredths of a typographic point.
        Send(SCI_STYLESETSIZEFRACTIONAL, STYLE_DEFAULT,
            SQARVO_EDITOR_FONT_DIP * SC_FONT_SIZE_MULTIPLIER * 72 / USER_DEFAULT_SCREEN_DPI);
        Send(SCI_STYLESETWEIGHT, STYLE_DEFAULT, SQARVO_EDITOR_FONT_WEIGHT);
        Send(SCI_STYLECLEARALL);
    }


    ScintillaPane::~ScintillaPane()
    {
        Close();
    }

    void ScintillaPane::Close() noexcept
    {
        if (parent_)
            RemoveWindowSubclass(parent_, ParentProc, reinterpret_cast<UINT_PTR>(this));
        if (child_)
        {
            // On this UI thread DestroyWindow synchronously releases the lexer.
            // Continuing after a failed destruction would unload live window code.
            if (!DestroyWindow(child_))
                std::terminate();
            child_ = nullptr;
        }
        if (lexilla_)
            FreeLibrary(lexilla_);
        if (scintilla_)
            FreeLibrary(scintilla_);
    }

    LRESULT ScintillaPane::Send(UINT message, WPARAM first, LPARAM second) const noexcept
    {
        return SendMessageW(child_, message, first, second);
    }

    void ScintillaPane::SetColors(COLORREF background, COLORREF foreground, COLORREF accent) noexcept
    {
        Send(SCI_STYLESETBACK, STYLE_DEFAULT, background);
        Send(SCI_STYLESETFORE, STYLE_DEFAULT, foreground);
        Send(SCI_STYLECLEARALL);
        Send(SCI_SETCARETFORE, foreground);
        for (auto style : { SCE_SQL_WORD, SCE_SQL_OPERATOR, SCE_SQL_STRING, SCE_SQL_CHARACTER })
            Send(SCI_STYLESETFORE, style, accent);
        Send(SCI_STYLESETBOLD, SCE_SQL_WORD, TRUE);
        Send(SCI_COLOURISE, 0, -1);
    }

    void ScintillaPane::Layout(RECT bounds, bool visible) noexcept
    {
        requestedBounds_ = bounds;
        visible_ = visible;
        ApplyLayout();
    }

    void ScintillaPane::ApplyLayout() noexcept
    {
        if (!child_ || !parent_)
            return;
        RECT client{};
        GetClientRect(parent_, &client);
        RECT clipped{};
        if (!visible_ || IsIconic(parent_) || !IntersectRect(&clipped, &requestedBounds_, &client))
        {
            if (GetFocus() == child_)
            {
                restoreFocus_ = true;
                if (GetForegroundWindow() == parent_ && !IsIconic(parent_) && IsWindowVisible(parent_))
                    SetFocus(parent_);
            }
            ShowWindow(child_, SW_HIDE);
            return;
        }
        if (!EqualRect(&clipped, &bounds_) || !(GetWindowLongPtrW(child_, GWL_STYLE) & WS_VISIBLE))
        {
            if (SetWindowPos(child_, HWND_TOP, clipped.left, clipped.top,
                clipped.right - clipped.left, clipped.bottom - clipped.top, SWP_NOACTIVATE | SWP_SHOWWINDOW))
                bounds_ = clipped;
        }
    }

    bool ScintillaPane::NeedsFocusRestore() const noexcept
    {
        return restoreFocus_ && visible_ && child_ && parent_ && IsWindowVisible(child_) &&
            !IsIconic(parent_) && GetForegroundWindow() == parent_;
    }

    void ScintillaPane::RestoreFocus(bool xamlOwnsFocus) noexcept
    {
        if (!NeedsFocusRestore())
            return;

        const auto focused = GetFocus();
        restoreFocus_ = false;
        // WinUI may park native focus on its input site during activation.
        // The standalone window has no other native content to reclaim focus from.
        if (!xamlOwnsFocus && (!focused || focused == parent_ || IsChild(parent_, focused)))
            Focus();
    }

    bool ScintillaPane::Focus() noexcept
    {
        if (child_ && IsWindowVisible(child_) && !IsIconic(parent_) && GetForegroundWindow() == parent_)
            SetFocus(child_);
        return child_ && GetFocus() == child_;
    }

    LRESULT CALLBACK ScintillaPane::ParentProc(HWND window, UINT message, WPARAM first,
        LPARAM second, UINT_PTR id, DWORD_PTR data)
    {
        auto* pane = reinterpret_cast<ScintillaPane*>(data);
        if (message == WM_NCDESTROY)
        {
            RemoveWindowSubclass(window, ParentProc, id);
            pane->parent_ = nullptr;
        }
        else if (message == WM_ACTIVATE)
        {
            pane->focusedBeforeDeactivation_ =
                LOWORD(first) == WA_INACTIVE && (pane->focusedBeforeDeactivation_ ||
                    (pane->child_ && GetFocus() == pane->child_));
        }
        else if ((message == WM_SYSCOMMAND && (first & 0xfff0) == SC_MINIMIZE) ||
            (message == WM_SHOWWINDOW && !first) ||
            (message == WM_SIZE && first == SIZE_MINIMIZED))
        {
            pane->restoreFocus_ |= pane->focusedBeforeDeactivation_ ||
                (pane->child_ && GetFocus() == pane->child_);
            if (message == WM_SIZE)
                pane->ApplyLayout();
        }
        else if (message == WM_SIZE)
        {
            pane->ApplyLayout();
        }
        return DefSubclassProc(window, message, first, second);
    }

    LRESULT CALLBACK ScintillaPane::ChildProc(HWND window, UINT message, WPARAM first,
        LPARAM second, UINT_PTR id, DWORD_PTR data)
    {
        auto* state = reinterpret_cast<ChildState*>(data);
        if (message == WM_GETOBJECT && static_cast<LONG>(second) == UiaRootObjectId)
            return UiaReturnRawElementProvider(window, first, second, state->provider.Get());
        if (message == WM_KILLFOCUS)
        {
            auto* pane = state->pane;
            const auto next = reinterpret_cast<HWND>(first);
            if (pane->parent_)
                pane->focusedBeforeDeactivation_ =
                    !next || (next != pane->parent_ && !IsChild(pane->parent_, next));
            if (pane->parent_ && (IsIconic(pane->parent_) || !IsWindowVisible(pane->parent_)))
                pane->restoreFocus_ = true;
        }
        if (message == WM_NCDESTROY)
        {
            RemoveWindowSubclass(window, ChildProc, id);
            state->pane->child_ = nullptr;
            UiaDisconnectProvider(state->provider.Get());
            UiaReturnRawElementProvider(window, 0, 0, nullptr);
            delete state;
        }
        return DefSubclassProc(window, message, first, second);
    }
}
