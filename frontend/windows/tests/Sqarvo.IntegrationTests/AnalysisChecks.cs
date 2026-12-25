using Sqarvo.Infrastructure.Sql;

internal static class AnalysisChecks
{
    public static void Run()
    {
        const string sql = "SELECT '前😀';\r\nSELECT 'é;😀';\nSELECT 2";
        var selection = Analysis.CurrentStatement(sql, "mysql", "ANSI_QUOTES", 20);
        if (selection.Start.Value != 15 || selection.End.Value != 29)
            throw new InvalidOperationException("Incorrect statement range");
        Reject(() => Analysis.CurrentStatement(sql, "mysql", null, 20), 7);
        Reject(() => Analysis.CurrentStatement(sql, "sqlite", null, 10), 14);
        Reject(() => Analysis.CurrentStatement(new string('a', 65537), "sqlite", null, 0), 3);
        const string ddl = "CREATE TABLE t(id INT,x TEXT)";
        const string expected = "CREATE TABLE t (\n    id INT,\n    x TEXT\n)";
        if (Analysis.FormatDdl(ddl, "sqlite", null) != expected ||
            Analysis.FormatDdl(new string('字', 30000), "sqlite", null) != null)
            throw new InvalidOperationException("Unexpected DDL display");
        Console.WriteLine("PASS SQL ABI v1: UTF-16 range, refusals, DDL formatting and fallback");
    }

    private static void Reject(Action action, int status)
    {
        try { action(); }
        catch (Analysis.Refusal e) when (e.Status == status) { return; }
        throw new InvalidOperationException("Unexpected execution scope");
    }
}
