"""Convert the project's symbolic SVG subset and brand mark, without rasterizing."""

import math
from pathlib import Path
import re
import xml.etree.ElementTree as ET

SVG = "{http://www.w3.org/2000/svg}"
FOREGROUND = "{Binding Path=(TextElement.Foreground), RelativeSource={RelativeSource Self}}"
PAINT = {"fill", "fill-rule", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin"}
FIELDS = {
    "svg": {"viewBox", "width", "height"},
    "g": {"transform"},
    "path": {"d", "fill-opacity"},
    "rect": {"x", "y", "width", "height", "rx"},
    "ellipse": {"cx", "cy", "rx", "ry"},
}


def number(value: str, *, positive=False) -> str:
    if not re.fullmatch(r"-?\d+(?:\.\d+)?", value) or not math.isfinite(float(value)):
        raise ValueError(f"invalid SVG number {value!r}")
    if positive and float(value) <= 0:
        raise ValueError(f"expected positive SVG number, got {value}")
    return value


def validate(node: ET.Element) -> str:
    tag = node.tag.removeprefix(SVG)
    if tag not in FIELDS or node.tag != SVG + tag:
        raise ValueError(f"unsupported SVG element {node.tag}")
    unknown = node.attrib.keys() - FIELDS[tag] - PAINT
    if unknown or (node.text or "").strip():
        raise ValueError(f"unsupported content in {tag}: {sorted(unknown)}")
    return tag


def paint(shape: ET.Element, style: dict, brand: bool) -> None:
    for attr in ("fill", "stroke"):
        color = style.get(attr, "none" if attr == "stroke" else "black")
        if color != "none":
            if not re.fullmatch(r"#[0-9a-fA-F]{6}|black", color):
                raise ValueError(f"unsupported SVG {attr}: {color}")
            shape.set(attr.title(), color if brand else FOREGROUND)
    if "Stroke" in shape.attrib:
        cap = {"butt": "Flat", "round": "Round", "square": "Square"}[
            style.get("stroke-linecap", "butt")
        ]
        join = {"round": "Round", "bevel": "Bevel", "miter": "Miter"}[
            style.get("stroke-linejoin", "miter")
        ]
        shape.set("StrokeThickness", number(style.get("stroke-width", "1"), positive=True))
        shape.set("StrokeStartLineCap", cap)
        shape.set("StrokeEndLineCap", cap)
        shape.set("StrokeLineJoin", join)
        if join == "Miter":
            shape.set("StrokeMiterLimit", "4")  # SVG default


def draw(parent, canvas, inherited, brand):
    for node in parent:
        if (node.tail or "").strip():
            raise ValueError("unexpected SVG text")
        if node.tag == SVG + "title" and not len(node):
            continue
        tag = validate(node)
        a = node.attrib
        style = inherited | {k: v for k, v in a.items() if k in PAINT}
        if tag == "g":
            group = ET.SubElement(canvas, "Canvas")
            if "transform" in a:
                match = re.fullmatch(r"translate\(([^,]+),([^)]+)\)", a["transform"])
                if not match:
                    raise ValueError("unsupported SVG group transform")
                transform = ET.SubElement(group, "Canvas.RenderTransform")
                ET.SubElement(transform, "TranslateTransform",
                              X=number(match[1]), Y=number(match[2]))
            draw(node, group, style, brand)
            continue
        if tag == "svg" or len(node):
            raise ValueError(f"unsupported nested SVG content in {tag}")
        shape = ET.SubElement(canvas, "Path")
        paint(shape, style, brand)
        if tag == "path":
            if "fill-opacity" in a:
                # WPF Path.Opacity would affect a stroke as well as the fill.
                opacity = number(a["fill-opacity"])
                if ("Fill" not in shape.attrib or "Stroke" in shape.attrib
                        or not 0 <= float(opacity) <= 1):
                    raise ValueError("expected fill-opacity in [0, 1] on a fill-only path")
                shape.set("Opacity", opacity)
            # WPF defaults to EvenOdd. SVG defaults to Nonzero. Preserve each
            # subpath and original precision, including implicit repeated commands.
            rule = {"nonzero": "F1", "evenodd": "F0"}[style.get("fill-rule", "nonzero")]
            data = a["d"].strip()
            if not re.fullmatch(r"[Mm][MmLlHhVvAaCcQqSsTtZz0-9,.\s+eE-]+", data):
                raise ValueError("unsupported SVG path data")
            shape.set("Data", f"{rule} {data}")
        elif tag == "rect":
            rect = ",".join([number(a["x"]), number(a["y"]),
                             number(a["width"], positive=True), number(a["height"], positive=True)])
            radius = number(a.get("rx", "0"))
            ET.SubElement(ET.SubElement(shape, "Path.Data"), "RectangleGeometry",
                          Rect=rect, RadiusX=radius, RadiusY=radius)
        elif tag == "ellipse":
            ET.SubElement(ET.SubElement(shape, "Path.Data"), "EllipseGeometry",
                          Center=number(a["cx"]) + "," + number(a["cy"]),
                          RadiusX=number(a["rx"], positive=True),
                          RadiusY=number(a["ry"], positive=True))


def vector(path: Path, *, brand=False) -> ET.Element:
    try:
        root = ET.parse(path).getroot()
        if validate(root) != "svg":
            raise ValueError("expected an SVG root")
        x, y, width, height = root.attrib["viewBox"].split()
        if (x, y) != ("0", "0"):
            raise ValueError("unsupported SVG viewBox origin")
        view = ET.Element("Viewbox", Stretch="Uniform")
        canvas = ET.SubElement(view, "Canvas", Width=number(width, positive=True),
                               Height=number(height, positive=True), ClipToBounds="True")
        draw(root, canvas, {k: v for k, v in root.items() if k in PAINT}, brand)
        if canvas.find(".//Path") is None:
            raise ValueError("empty SVG")
        return view
    except (ET.ParseError, KeyError, ValueError) as error:
        raise ValueError(f"{path}: {error}") from error
