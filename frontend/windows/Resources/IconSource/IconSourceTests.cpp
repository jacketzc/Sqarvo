#include "WinUIIconSource.hpp"

#include <filesystem>
#include <fstream>
#include <iostream>
#include <iterator>

int main(int argc, char** argv)
{
    using namespace sqarvo;
    if (argc != 3) {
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
    const auto& logo = windows::resolve_icon(windows::BrandLogo{});
    const std::filesystem::path logo_path{argv[2]};
    std::ifstream logo_file(logo_path, std::ios::binary);
    const std::string logo_bytes{std::istreambuf_iterator<char>{logo_file}, {}};
    if (!logo_file || logo.filename != logo_path.filename().string() || logo.bytes != logo_bytes) {
        return 6;
    }

    winrt::init_apartment();
    for (const auto svg : {
            R"(<svg><path style="fill:inherit"/></svg>)",
            R"(<svg><path fill="inherit"/></svg>)",
            R"(<svg><path fill="none"/></svg>)"}) {
        try {
            windows::detail::theme_svg(svg, {});
            return 7;
        } catch (const winrt::hresult_invalid_argument&) {
        }
    }
    try {
        windows::detail::theme_svg("<svg>", {});
        return 8;
    } catch (const winrt::hresult_error&) {
    }
    try {
        windows::make_icon("objects.create", resources::Density::compact, nullptr).get();
        return 9;
    } catch (const winrt::hresult_invalid_argument&) {
    }
    winrt::uninit_apartment();

    std::cout << "PASS: catalog and brand SVG bytes, invalid requests and SVG errors\n";
}
