#pragma once

#include <array>
#include <optional>

namespace sqarvo::layout {

enum class Panel { Navigation, Inspector };

struct PanelMetrics {
    int preferred;
    int minimum;
    int maximum;
    bool operator==(const PanelMetrics&) const = default;
};

// Supply the selected tier's sidebar/inspector, workspace_target_width,
// panel_handle and panel_recovery metrics. Scale is for user widths only.
struct Metrics {
    PanelMetrics panels[2];
    int workspace_target;
    int handle;
    int recovery;
    double scale;
    bool operator==(const Metrics&) const = default;
};

struct Preferences {
    std::array<std::optional<int>, 2> widths{}; // Compact units, or the tier default.
    std::array<bool, 2> shown{true, true};
    bool operator==(const Preferences&) const = default;
};

struct Allocation {
    std::array<int, 2> panels{}; // Zero means hidden, with no handle.
    int workspace{};
    bool operator==(const Allocation&) const = default;
};

// UI-independent shell.layout state. Persist only preferences(). The caller
// supplies trusted shared metrics and content width in logical units.
class PanelLayout {
public:
    explicit PanelLayout(Metrics compact, std::optional<Preferences> saved = {});
    void resize(int content_width, Metrics tier);
    void toggle(Panel panel);
    void set_focus(bool enabled);
    void drag(Panel panel, int requested_width);
    void reset_width(Panel panel);

    [[nodiscard]] Preferences preferences() const { return preferences_; }
    [[nodiscard]] Allocation allocation() const { return allocation_; }
    [[nodiscard]] bool focus() const { return focus_; }

private:
    [[nodiscard]] int preferred(std::size_t panel) const;
    void solve();

    Metrics metrics_;
    Preferences preferences_;
    int width_{};
    Allocation allocation_;
    bool focus_{};
    std::optional<Panel> priority_;
    std::array<bool, 2> folded_{};
};

}
