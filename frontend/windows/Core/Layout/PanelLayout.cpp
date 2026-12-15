#include "PanelLayout.h"

#include <algorithm>
#include <cmath>

namespace sqarvo::layout {

PanelLayout::PanelLayout(Metrics compact, std::optional<Preferences> saved)
    : metrics_(compact),
      preferences_(saved.value_or(Preferences{}))
{
}

void PanelLayout::resize(int content_width, Metrics tier)
{
    content_width = std::max(0, content_width);
    // Repeated size notifications keep the exact drag allocation in this tier.
    // A real size or tier change reapplies the normalized preference.
    if (content_width == width_ && tier == metrics_) {
        return;
    }
    width_ = content_width;
    metrics_ = tier;
    solve();
}

int PanelLayout::preferred(std::size_t panel) const
{
    const auto limits = metrics_.panels[panel];
    const auto saved = preferences_.widths[panel];
    if (!saved) {
        return limits.preferred;
    }
    return static_cast<int>(std::clamp(std::round(*saved * metrics_.scale),
        static_cast<double>(limits.minimum), static_cast<double>(limits.maximum)));
}

void PanelLayout::toggle(Panel panel)
{
    const auto index = static_cast<std::size_t>(panel);
    if (allocation_.panels[index] > 0) {
        preferences_.shown[index] = false;
        if (priority_ == panel) {
            priority_.reset();
        }
    } else {
        focus_ = false;
        preferences_.shown[index] = true;
        priority_ = panel;
    }
    folded_[index] = false;
    solve();
}

void PanelLayout::set_focus(bool enabled)
{
    focus_ = enabled;
    solve();
}

void PanelLayout::drag(Panel panel, int requested_width)
{
    const auto index = static_cast<std::size_t>(panel);
    if (allocation_.panels[index] == 0) {
        return;
    }

    const auto other = 1 - index;
    const bool other_visible = allocation_.panels[other] > 0;
    const auto limits = metrics_.panels[index];
    int budget = width_ - metrics_.workspace_target - metrics_.handle;
    if (other_visible) {
        budget -= metrics_.handle;
    }
    const int reserved = other_visible ? metrics_.panels[other].minimum : 0;
    const int width = std::clamp(requested_width, limits.minimum,
        std::min(limits.maximum, budget - reserved));
    preferences_.widths[index] = static_cast<int>(std::round(width / metrics_.scale));
    allocation_.panels[index] = width;
    allocation_.workspace = width_ - width - metrics_.handle;
    if (other_visible) {
        allocation_.panels[other] = std::min(preferred(other), budget - width);
        allocation_.workspace -= allocation_.panels[other] + metrics_.handle;
    }
}

void PanelLayout::reset_width(Panel panel)
{
    const auto index = static_cast<std::size_t>(panel);
    if (allocation_.panels[index] > 0) {
        preferences_.widths[index].reset();
        solve();
    }
}

void PanelLayout::solve()
{
    allocation_ = Allocation{{}, width_};
    if (focus_) {
        return;
    }

    const int normal_recovery = metrics_.workspace_target + preferred(0)
        + metrics_.panels[1].minimum + 2 * metrics_.handle + metrics_.recovery;
    if (preferences_.shown[0] && preferences_.shown[1] && width_ >= normal_recovery) {
        priority_.reset();
    }

    const std::size_t first = priority_ == Panel::Inspector ? 1 : 0;
    for (const auto index : {first, 1 - first}) {
        if (!preferences_.shown[index]) {
            continue;
        }
        const int available = allocation_.workspace - metrics_.workspace_target - metrics_.handle;
        int threshold = metrics_.panels[index].minimum;
        if (folded_[index] && priority_ != static_cast<Panel>(index)) {
            threshold += metrics_.recovery;
        }
        folded_[index] = available < threshold;
        if (!folded_[index]) {
            const int width = std::min(preferred(index), available);
            allocation_.panels[index] = width;
            allocation_.workspace -= width + metrics_.handle;
        }
    }
}

}
