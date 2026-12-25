using Sqarvo.Desktop.Controls.Grid;
using static GridTests.Fixtures;

namespace GridTests;

// The same Win32 message decoder used by the HWND hook, without injecting desktop input.
internal static class WheelRouting
{
    internal static void CheckMessages()
    {
        const int vertical = 0x20A, horizontal = 0x20E;
        static nint Data(int delta, int keys) => (delta << 16) | keys;
        Check(HorizontalWheel.Decode(vertical, Data(-120, 0)) == null, "plain wheel stays vertical");
        Check(HorizontalWheel.Decode(vertical, Data(-120, 12)) == null, "Ctrl+Shift is not Shift");
        var right = HorizontalWheel.Decode(vertical, Data(-120, 4))!.Value;
        var left = HorizontalWheel.Decode(vertical, Data(120, 4))!.Value;
        Check(right.Move(0, 200) == (120, true) && left.Move(120, 200) == (0, true), "Shift direction");
        Check(right.Move(200, 200) == (200, true) && left.Move(0, 200) == (0, true),
            "no vertical fall-through at either limit");
        var small = HorizontalWheel.Decode(vertical, Data(-8, 4))!.Value;
        Check(small.Move(197, 200) == (200, true) && small.Move(12, 200) == (20, true), "small deltas");
        var native = HorizontalWheel.Decode(horizontal, Data(-120, 0))!.Value;
        Check(native.Move(200, 200) == (80, true) && native.Move(0, 200) == (0, false),
            "native horizontal wheel direction and boundary routing");
        Console.WriteLine("PASS grid Shift+wheel decoding, direction, bounds and native horizontal wheel");
    }
}
