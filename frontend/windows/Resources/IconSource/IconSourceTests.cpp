#include "WinUIIconSource.hpp"

#include <filesystem>
#include <fstream>
#include <iostream>
#include <iterator>

int main(int argc, char** argv)
{
    using namespace sqarvo;
    if (argc != 2) {
        return 1;
    }
    const std::filesystem::path originals{argv[1]};
    for (const auto& icon : resources::icons) {
        for (std::size_t tier = 0; tier < icon.svg.size(); ++tier) {
            const auto selected = windows::resolve_icon(icon.id, static_cast<resources::Density>(tier));
            if (const auto* expected = icon.svg[tier]) {
                const auto* actual = std::get_if<resources::Svg>(&selected.artwork);
                if (!actual || actual->filename != expected->filename) {
                    return 2;
                }
                std::ifstream file(originals / actual->filename, std::ios::binary);
                const std::string bytes{std::istreambuf_iterator<char>{file}, {}};
                if (!file || bytes != actual->bytes) {
                    std::cerr << "SVG bytes differ: " << actual->filename << '\n';
                    return 3;
                }
            } else {
                const auto* actual = std::get_if<windows::Glyph>(&selected.artwork);
                if (!actual || actual->name != icon.glyph_name || actual->code != icon.glyph) {
                    return 4;
                }
            }
        }
    }

    for (const auto density : {resources::Density::compact, static_cast<resources::Density>(-1)}) {
        try {
            const auto id = density == resources::Density::compact ? "missing.icon" : "objects.create";
            windows::resolve_icon(id, density);
            return 5;
        } catch (const std::invalid_argument&) {
        }
    }
    std::cout << "PASS: catalog source selection, original SVG bytes and invalid requests\n";
}
