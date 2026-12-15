#include "GridModel.hpp"

#include <algorithm>
#include <cmath>
#include <stdexcept>
#include <utility>

namespace sqarvo::grid {
namespace {

std::vector<double> edges_for(const std::vector<double>& widths, double minimum) {
    std::vector<double> edges{0};
    for (double width : widths) {
        const double right = edges.back() + width;
        if (!std::isfinite(right) || width < minimum || right <= edges.back()) {
            throw std::invalid_argument("invalid column width or extent");
        }
        edges.push_back(right);
    }
    return edges;
}

} // namespace

bool Rect::contains(Address cell) const noexcept {
    return cell.row >= row_begin && cell.row < row_end &&
           cell.column >= column_begin && cell.column < column_end;
}

GridModel::GridModel(std::uint64_t page, std::uint32_t rows, std::vector<double> widths,
                     double row_height, double minimum_width, std::size_t slot_limit)
    : page_(page), rows_(rows), widths_(std::move(widths)), row_height_(row_height),
      minimum_width_(minimum_width), slot_limit_(slot_limit) {
    if (!std::isfinite(row_height) || row_height <= 0 ||
        !std::isfinite(rows * row_height) ||
        !std::isfinite(minimum_width) || minimum_width <= 0 || slot_limit == 0) {
        throw std::invalid_argument("invalid grid geometry or slot budget");
    }
    edges_ = edges_for(widths_, minimum_width_);
}

void GridModel::layout(Viewport viewport) {
    if (!std::isfinite(viewport.x) || !std::isfinite(viewport.y) ||
        !std::isfinite(viewport.width) || !std::isfinite(viewport.height) ||
        viewport.width < 0 || viewport.height < 0) {
        throw std::invalid_argument("invalid viewport");
    }

    Rect next;
    const double bottom = rows_ * row_height_;
    if (!widths_.empty()) {
        viewport.x = std::clamp(viewport.x, 0.0, std::max(0.0, edges_.back() - viewport.width));
        viewport.y = std::clamp(viewport.y, 0.0, std::max(0.0, bottom - viewport.height));
        const double right = std::min(edges_.back(), viewport.x + viewport.width);
        const double end_y = std::min(bottom, viewport.y + viewport.height);
        if (right > viewport.x && end_y > viewport.y) {
            next = {
                static_cast<std::size_t>(std::min<double>(rows_, std::floor(viewport.y / row_height_))),
                static_cast<std::size_t>(std::min<double>(rows_, std::ceil(end_y / row_height_))),
                static_cast<std::size_t>(std::upper_bound(edges_.begin(), edges_.end(), viewport.x) - edges_.begin() - 1),
                static_cast<std::size_t>(std::lower_bound(edges_.begin(), edges_.end(), right) - edges_.begin())
            };
        }
    }

    const auto columns = next.column_end - next.column_begin;
    const auto rows = next.row_end - next.row_begin;
    if (columns && rows > slot_limit_ / columns) {
        throw std::length_error("viewport exceeds grid slot budget");
    }
    if (slots_.size() < rows * columns) {
        slots_.resize(rows * columns);
    }
    for (auto& slot : slots_) {
        if (slot && !next.contains(*slot)) {
            slot.reset();
        }
    }
    auto free = slots_.begin();
    for (auto row = next.row_begin; row < next.row_end; ++row) {
        for (auto col = next.column_begin; col < next.column_end; ++col) {
            const Address cell{page_, row, col};
            if (!visible_.contains(cell)) {
                free = std::find(free, slots_.end(), std::nullopt);
                *free++ = cell;
            }
        }
    }
    viewport_ = viewport;
    visible_ = next;
}

double GridModel::column_edge(std::size_t column) const {
    if (column >= widths_.size()) {
        throw std::out_of_range("invalid column");
    }
    return edges_[column + 1] - viewport_.x;
}

void GridModel::drag_column(std::size_t column, double pointer_x, double grab_offset) {
    auto widths = widths_;
    auto& width = widths.at(column);
    const double requested = pointer_x - grab_offset + viewport_.x - edges_[column];
    if (!std::isfinite(requested)) {
        throw std::invalid_argument("invalid drag position");
    }
    width = std::max(minimum_width_, requested);
    auto edges = edges_for(widths, minimum_width_);
    widths_.swap(widths);
    edges_.swap(edges);
    try {
        layout(viewport_);
    } catch (...) {
        widths_.swap(widths);
        edges_.swap(edges);
        throw;
    }
}

void GridModel::validate(Address cell) const {
    if (cell.page != page_ || cell.row >= rows_ || cell.column >= widths_.size()) {
        throw std::out_of_range("cell is outside the current grid page");
    }
}

// Adapted from the PoC SelectionModel's anchor/focus rectangle.
void GridModel::select(Address cell, bool extend) {
    validate(cell);
    if (!extend || !anchor_) {
        anchor_ = cell;
    }
    focus_ = cell;
}

std::optional<Rect> GridModel::selection() const noexcept {
    if (!focus_) {
        return std::nullopt;
    }
    return Rect{
        std::min(anchor_->row, focus_->row), std::max(anchor_->row, focus_->row) + 1,
        std::min(anchor_->column, focus_->column), std::max(anchor_->column, focus_->column) + 1
    };
}

bool GridModel::selected(Address cell) const noexcept {
    const auto range = selection();
    return cell.page == page_ && range && range->contains(cell);
}

void GridModel::clear_selection() noexcept {
    anchor_.reset();
    focus_.reset();
}

void GridModel::set_draft(Address cell, std::string text) {
    validate(cell);
    drafts_.insert_or_assign(cell, std::move(text));
}

const std::string* GridModel::draft(Address cell) const {
    const auto found = drafts_.find(cell);
    return found == drafts_.end() ? nullptr : &found->second;
}

void GridModel::erase_draft(Address cell) {
    drafts_.erase(cell);
}

void GridModel::release() noexcept {
    rows_ = 0;
    std::vector<double>{}.swap(widths_);
    std::vector<double>{}.swap(edges_);
    std::vector<std::optional<Address>>{}.swap(slots_);
    clear_selection();
    drafts_.clear();
    visible_ = {};
    viewport_ = {};
}

} // namespace sqarvo::grid
