#include "PanelLayout.h"

#include <cstdlib>
#include <iostream>

using namespace sqarvo::layout;

namespace {
// Synthetic logical metrics exercise the contract independently of catalog values.
constexpr Metrics compact{{{30, 20, 60}, {40, 25, 70}}, 100, 2, 5, 1.0};
constexpr Metrics large{{{45, 30, 90}, {60, 38, 105}}, 150, 3, 8, 1.5};

void check(bool passed, const char* step)
{
    if (!passed) {
        std::cerr << step << '\n';
        std::exit(EXIT_FAILURE);
    }
}
}

int main()
{
    PanelLayout layout(compact);
    layout.resize(174, compact);
    check(layout.allocation() == Allocation{{30, 40}, 100}, "initial allocation");
    layout.resize(159, compact);
    check(layout.allocation() == Allocation{{30, 25}, 100}, "compress inspector first");
    layout.resize(158, compact);
    check(layout.allocation() == Allocation{{30, 0}, 126}, "fold inspector before shrinking navigation");
    layout.resize(122, compact);
    check(layout.allocation() == Allocation{{20, 0}, 100}, "compress navigation");
    layout.resize(121, compact);
    check(layout.allocation() == Allocation{{0, 0}, 121}, "fold navigation");
    layout.resize(126, compact);
    check(layout.allocation().panels[0] == 0, "navigation recovery margin");
    layout.resize(127, compact);
    check(layout.allocation().panels[0] == 25, "navigation recovery at equality");
    layout.resize(163, compact);
    check(layout.allocation().panels[1] == 0, "inspector recovery margin");
    layout.resize(164, compact);
    check(layout.allocation() == Allocation{{30, 30}, 100}, "inspector recovers at equality");

    layout.resize(142, compact);
    layout.toggle(Panel::Inspector);
    check(layout.allocation() == Allocation{{0, 40}, 100}, "explicit show takes priority");
    layout.resize(164, compact);
    check(layout.allocation() == Allocation{{30, 30}, 100}, "normal priority returns");
    layout.drag(Panel::Inspector, 70);
    check(layout.allocation() == Allocation{{20, 40}, 100}, "drag retains opposite visible panel");
    check(layout.preferences().widths[0] == 30, "drag preserves opposite preference");
    layout.resize(300, compact);
    layout.drag(Panel::Inspector, 53);
    const auto saved = layout.preferences();
    layout.resize(400, large);
    check(layout.allocation().panels[1] == 80, "custom preference maps to new density");
    layout.resize(300, compact);
    check(layout.preferences() == saved && layout.allocation().panels[1] == 53,
          "density round trip preserves preference");

    layout.toggle(Panel::Navigation);
    layout.set_focus(true);
    check(layout.allocation() == Allocation{{0, 0}, 300}, "focus hides both panels");
    layout.drag(Panel::Inspector, 70);
    check(layout.preferences().widths[1] == 53, "hidden handle cannot drag");
    layout.set_focus(false);
    check(layout.allocation().panels[0] == 0, "manual hide survives focus and growth");
    layout.set_focus(true);
    layout.toggle(Panel::Navigation);
    check(!layout.focus() && layout.allocation().panels[0] == 30, "panel toggle exits focus and shows");
    layout.reset_width(Panel::Inspector);
    check(layout.allocation().panels[1] == 40, "double-click resets current preference");
    layout.resize(0, compact);
    check(layout.allocation() == Allocation{}, "empty content allocation");
    std::cout << "shell.layout contract checks passed\n";
}
