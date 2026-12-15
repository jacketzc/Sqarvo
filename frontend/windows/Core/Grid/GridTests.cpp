#include "GridModel.hpp"

#include <algorithm>
#include <iostream>
#include <limits>
#include <set>
#include <stdexcept>
#include <utility>

using namespace sqarvo::grid;

#define CHECK(condition) do { if (!(condition)) throw std::runtime_error(#condition); } while (false)

template<class Error, class Action>
void rejects(Action action) {
    try {
        action();
    } catch (const Error&) {
        return;
    }
    throw std::runtime_error("expected exception");
}

void check_bindings(const GridModel& model) {
    std::set<Address> seen;
    for (const auto& slot : model.slots()) {
        if (slot) {
            CHECK(model.visible().contains(*slot));
            CHECK(seen.insert(*slot).second);
        }
    }
    const auto v = model.visible();
    CHECK(seen.size() == (v.row_end - v.row_begin) * (v.column_end - v.column_begin));
}

void scale(std::uint32_t rows, std::size_t columns) {
    GridModel model(11, rows, std::vector<double>(columns, 50), 20, 20, 32, {8, 256});
    CHECK(model.slots().empty());
    model.layout({0, 0, 150, 80});
    CHECK(model.slots().size() == 12);
    check_bindings(model);
    const Address retained{11, 1, 1};
    const auto index = std::find(model.slots().begin(), model.slots().end(), retained)
                       - model.slots().begin();
    CHECK(index >= 0 && static_cast<std::size_t>(index) < model.slots().size());
    model.select({11, 0, 0}, false);
    model.select(retained, true);
    model.set_draft(retained, "draft");

    model.layout({50, 20, 150, 80});
    check_bindings(model);
    CHECK(model.slots()[static_cast<std::size_t>(index)] == retained);
    model.layout({1e9, 1e9, 150, 80});
    check_bindings(model);
    CHECK(model.visible().row_end == rows && model.visible().row_begin == rows - 4);
    CHECK(model.visible().column_end == columns && model.visible().column_begin == columns - 3);
    CHECK(model.slots().size() == 12);
    CHECK(std::find(model.slots().begin(), model.slots().end(), retained) == model.slots().end());
    CHECK(model.focus() == retained);
    model.layout({0, 0, 150, 80});
    check_bindings(model);
    CHECK(model.selected(retained) && model.selected({11, 0, 1}));
    CHECK(!model.selected({12, 1, 1}) && !model.selected({11, 2, 1}));
    CHECK(model.draft(retained) && *model.draft(retained) == "draft");
    model.release();
    model.layout({0, 0, 150, 80});
    CHECK(model.slots().empty() && !model.focus() && !model.selection() && !model.draft(retained));
    rejects<std::out_of_range>([&] { model.select(retained, false); });
    GridModel replacement(12, rows, std::vector<double>(columns, 50), 20, 20, 32, {8, 256});
    rejects<std::out_of_range>([&] { replacement.set_draft(retained, "stale"); });
    std::cout << rows << " x " << columns << ": 12 reused slots, selection/draft restored, released\n";
}

void geometry() {
    GridModel model(1, 20, {40, 65, 55, 100}, 20, 15, 25, {0, 0});
    model.layout({45, 19, 90, 21});
    CHECK(model.visible().column_begin == 1 && model.visible().column_end == 3);
    CHECK(model.visible().row_begin == 0 && model.visible().row_end == 2);
    check_bindings(model);
    const double press = model.column_edge(1) - 3;
    model.begin_column_drag(1, press);
    model.update_column_drag(press);
    CHECK(model.column_width(1) == 65);
    model.layout({55, 19, 90, 21}); // Scroll after pointer-down.
    model.update_column_drag(press + 100);
    CHECK(model.column_width(1) == 175 && model.column_edge(1) == 160);
    model.update_column_drag(-100);
    model.end_column_drag();
    CHECK(model.column_width(1) == 15);
    check_bindings(model);
    rejects<std::length_error>([&] { model.layout({0, 0, 1000, 1000}); });
    check_bindings(model);
    rejects<std::invalid_argument>([&] {
        model.layout({std::numeric_limits<double>::infinity(), 0, 30, 30});
    });
    model.layout({0, 0, 0, 40});
    CHECK(std::none_of(model.slots().begin(), model.slots().end(),
                       [](const auto& slot) { return slot.has_value(); }));
    GridModel empty(2, 0, {45}, 20, 15, 5, {0, 0});
    empty.layout({0, 0, 90, 40});
    CHECK(empty.slots().empty() && empty.column_edge(0) == 45);
}

void drag_at_right_edge() {
    GridModel model(3, 10, {100, 100}, 20, 15, 16, {2, 5});
    model.layout({100, 0, 100, 20});
    model.begin_column_drag(1, model.column_edge(1));
    model.update_column_drag(80);
    CHECK(model.column_width(1) == 80);
    CHECK(model.visible().column_begin == 0);
    check_bindings(model);
    model.layout({80, 20, 100, 20}); // Host acknowledges clamp and rebinds rows.
    model.update_column_drag(80);
    CHECK(model.column_width(1) == 80);
    CHECK(model.slots()[0].has_value() && model.slots()[0]->row == 1);
    model.update_column_drag(100);
    CHECK(model.column_width(1) == 100 && model.column_edge(1) == 100);
    CHECK(model.visible().column_begin == 1);
    check_bindings(model);
    model.update_column_drag(80);
    model.layout({70, 20, 100, 20}); // Real horizontal scroll.
    model.update_column_drag(80);
    CHECK(model.column_width(1) == 50);
    model.update_column_drag(110);
    CHECK(model.column_width(1) == 80 && model.column_edge(1) == 110);

    model.layout({60, 20, 100, 20});
    model.update_column_drag(110);
    CHECK(model.column_width(1) == 70 && model.column_edge(1) == 110);
    model.layout({50, 20, 100, 20});
    model.update_column_drag(120);
    CHECK(model.column_width(1) == 70 && model.column_edge(1) == 120);
    model.update_column_drag(110);
    CHECK(model.column_width(1) == 60 && model.column_edge(1) == 110);
    check_bindings(model);
    model.end_column_drag();
    rejects<std::logic_error>([&] { model.update_column_drag(80); });
}

void draft_budget() {
    GridModel model(4, 10, {100, 100}, 20, 15, 16, {2, 5});
    const Address first{4, 0, 0}, second{4, 0, 1}, third{4, 1, 0};
    model.set_draft(first, "abc");
    model.set_draft(second, "de");
    rejects<std::length_error>([&] { model.set_draft(third, ""); });
    CHECK(!model.draft(third));
    rejects<std::length_error>([&] { model.set_draft(second, "def"); });
    CHECK(model.draft(second) && *model.draft(second) == "de");
    std::string oversized = "a";
    oversized.reserve(1024 * 1024);
    model.set_draft(first, std::move(oversized));
    CHECK(model.draft(first) && model.draft(first)->capacity() < 1024 * 1024);
    model.set_draft(second, "bcde");
    CHECK(*model.draft(first) == "a" && *model.draft(second) == "bcde");
    model.erase_draft(second);
    rejects<std::length_error>([&] { model.set_draft(third, "12345"); });
    CHECK(!model.draft(third));
    model.set_draft(third, "1234");
    model.release();
    CHECK(!model.draft(first) && !model.draft(third));
    rejects<std::out_of_range>([&] { model.set_draft(first, ""); });
}

int main() {
    try {
        scale(1000, 20);
        scale(100000, 30);
        scale(1000000, 20);
        scale(10000, 200);
        geometry();
        drag_at_right_edge();
        draft_budget();
        std::cout << "Drag clamp and draft budgets passed\n";
        std::cout << "Geometry, drag, and invalid input checks passed\n";
    } catch (const std::exception& failure) {
        std::cerr << failure.what() << '\n';
        return 1;
    }
}
