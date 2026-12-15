#pragma once

#include "IconSource.hpp"

#include <cwchar>
#include <winrt/Microsoft.UI.Xaml.Controls.h>
#include <winrt/Microsoft.UI.Xaml.Media.Imaging.h>
#include <winrt/Windows.Data.Xml.Dom.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Storage.Streams.h>

namespace sqarvo::windows {
namespace detail {
inline winrt::hstring theme_svg(std::string_view bytes, winrt::Windows::UI::Color color)
{
    using namespace winrt::Windows::Data::Xml::Dom;
    XmlDocument document;
    document.LoadXml(winrt::to_hstring(bytes));

    wchar_t rgb[8]{};
    std::swprintf(rgb, std::size(rgb), L"#%02X%02X%02X",
        static_cast<unsigned>(color.R), static_cast<unsigned>(color.G),
        static_cast<unsigned>(color.B));

    // Replace only explicit monochrome paint. Keep all geometry and SVG opacity.
    bool has_paint = false;
    for (const auto& node : document.GetElementsByTagName(L"*")) {
        const auto element = node.as<XmlElement>();
        if (element.GetAttributeNode(L"style") || element.TagName() == L"style") {
            throw winrt::hresult_invalid_argument(L"Unsupported symbolic SVG style");
        }
        for (const auto* attribute : {L"fill", L"stroke"}) {
            if (!element.GetAttributeNode(attribute)) {
                continue;
            }
            const auto paint = element.GetAttribute(attribute);
            if (paint == L"none") {
                continue;
            }
            if (paint != L"#2e3436") {
                throw winrt::hresult_invalid_argument(L"Unsupported symbolic SVG paint");
            }
            element.SetAttribute(attribute, rgb);
            has_paint = true;
        }
    }
    if (!has_paint) {
        throw winrt::hresult_invalid_argument(L"Missing symbolic SVG paint");
    }
    return document.GetXml();
}
inline winrt::Windows::Foundation::IAsyncOperation<winrt::Microsoft::UI::Xaml::Controls::Image>
load_svg(std::string bytes)
{
    using namespace winrt::Microsoft::UI::Xaml;
    using namespace winrt::Microsoft::UI::Xaml::Media::Imaging;
    using namespace winrt::Windows::Storage::Streams;

    InMemoryRandomAccessStream stream;
    DataWriter writer{stream};
    const auto* data = reinterpret_cast<const std::uint8_t*>(bytes.data());
    writer.WriteBytes({data, data + bytes.size()});
    co_await writer.StoreAsync();
    writer.DetachStream();
    stream.Seek(0);

    SvgImageSource image_source;
    if (co_await image_source.SetSourceAsync(stream) != SvgImageSourceLoadStatus::Success) {
        throw std::runtime_error("Unable to load SVG artwork");
    }
    Controls::Image image;
    image.Stretch(Media::Stretch::Uniform);
    image.Source(image_source);
    co_return image;
}
}

// Call on the XAML thread with the current theme/state brush. Recreate the
// element when that brush changes. The caller owns layout and accessible labels.
inline winrt::Windows::Foundation::IAsyncOperation<winrt::Microsoft::UI::Xaml::FrameworkElement>
make_icon(std::string id, resources::Density density,
    winrt::Microsoft::UI::Xaml::Media::SolidColorBrush foreground)
{
    using namespace winrt::Microsoft::UI::Xaml;
    using namespace winrt::Microsoft::UI::Xaml::Controls;

    const auto source = resolve_icon(id, density);
    if (!foreground) {
        throw winrt::hresult_invalid_argument(L"Missing icon foreground brush");
    }

    if (const auto* glyph = std::get_if<Glyph>(&source.artwork)) {
        FontIcon icon;
        icon.FontFamily(Media::FontFamily{resources::fluent_font});
        icon.Glyph(winrt::hstring{std::wstring_view(&glyph->code, 1)});
        icon.FontSize(source.size_dips);
        icon.Foreground(foreground);
        co_return icon;
    }

    const auto color = foreground.Color();
    const auto opacity = foreground.Opacity() * color.A / 255.0;
    const auto svg = detail::theme_svg(std::get<resources::Svg>(source.artwork).bytes, color);

    auto image = co_await detail::load_svg(winrt::to_string(svg));
    image.Width(source.size_dips);
    image.Height(source.size_dips);
    image.Opacity(opacity);
    co_return image;
}

// Call on the XAML thread. Layout comes from the SVG and the caller's container.
inline winrt::Windows::Foundation::IAsyncOperation<winrt::Microsoft::UI::Xaml::FrameworkElement>
make_icon(BrandLogo logo)
{
    co_return co_await detail::load_svg(std::string(resolve_icon(logo).bytes));
}
}
