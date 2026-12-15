#pragma once

#include "WindowsResources.g.h"

#include <stdexcept>
#include <variant>

namespace sqarvo::windows {
struct BrandLogo {};

inline const resources::Svg& resolve_icon(BrandLogo)
{
    if (resources::logo.bytes.empty()) {
        throw std::logic_error("Missing brand logo artwork");
    }
    return resources::logo;
}

struct Glyph {
    std::string_view name;
    wchar_t code;
};

struct IconSource {
    std::variant<resources::Svg, Glyph> artwork;
    int size_dips;
};

inline IconSource resolve_icon(std::string_view id, resources::Density density)
{
    const auto tier = static_cast<std::size_t>(density);
    if (tier >= resources::TierValues{}.size()) {
        throw std::invalid_argument("Invalid icon density");
    }

    const auto* icon = resources::find_icon(id);
    if (!icon) {
        throw std::invalid_argument("Unknown icon semantic ID");
    }
    if (const auto* svg = icon->svg[tier]; svg && !svg->bytes.empty()) {
        return {*svg, icon->size[tier]};
    }
    if (icon->glyph && !icon->glyph_name.empty()) {
        return {Glyph{icon->glyph_name, icon->glyph}, icon->size[tier]};
    }
    throw std::logic_error("Missing icon artwork for density");
}
}
