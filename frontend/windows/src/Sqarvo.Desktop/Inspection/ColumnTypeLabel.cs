using System.Globalization;
using System.Windows.Data;
using Sqarvo.Infrastructure.Metadata;

namespace Sqarvo.Desktop.Inspection;

/// <summary>Keep the driver spelling, falling back to the same type tokens as Linux TableColumn.</summary>
internal sealed class ColumnTypeLabel : IMultiValueConverter
{
    internal static string? Resolve(MetadataType type)
    {
        if (!string.IsNullOrWhiteSpace(type.OriginalTypeName)) return type.OriginalTypeName;
        // MetadataTypeKind mirrors the protocol. Only unknown types need a localized label.
        return type.Kind == MetadataTypeKind.Unknown || !Enum.IsDefined(type.Kind)
            ? null : type.Kind.ToString().ToLowerInvariant();
    }

    public object Convert(object[] values, Type targetType, object parameter, CultureInfo culture) =>
        values[0] is MetadataType type ? Resolve(type) ?? values[1] : "";

    public object[] ConvertBack(object value, Type[] targetTypes, object parameter, CultureInfo culture) =>
        throw new NotSupportedException();
}
