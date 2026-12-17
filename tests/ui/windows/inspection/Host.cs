global using System;
global using System.Linq;
global using System.Threading;
global using System.Threading.Tasks;
using System.Reflection;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Grpc.Core;
using Sqarvo.Common.V1;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Inspection;
using Sqarvo.Infrastructure.Metadata;
using Sqarvo.Services.V1;

// Call the real generated client and reader with synthetic in-memory responses only.
internal sealed class Host : CallInvoker
{
    private static readonly MetadataObject Table = new("fixture", "main", "", "t", MetadataKind.Table);
    private static readonly MetadataObject Other = Table with { Catalog = "temp" };
    private const string Raw = "CREATE TABLE t(id INT,x TEXT)";
    private readonly TaskCompletionSource<object> late = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource started = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private int calls;
    private CancellationToken delayedToken;

    [STAThread]
    public static int Main(string[] args)
    {
        var host = new Host();
        var reader = (MetadataReader)Activator.CreateInstance(typeof(MetadataReader),
            BindingFlags.Instance | BindingFlags.NonPublic, null, [host, Table.SessionId], null)!;
        if (args is ["--isolated-uia"]) return host.Show(reader);
        host.Check(reader).WaitAsync(TimeSpan.FromSeconds(15)).GetAwaiter().GetResult();
        CheckResources(reader);
        return 0;
    }

    private static void CheckResources(MetadataReader reader)
    {
        var app = new Application();
        foreach (string catalog in new[] { "Strings.en", "Resources.compact" })
            app.Resources.MergedDictionaries.Add(new ResourceDictionary
            {
                Source = new Uri($"/Sqarvo;component/Generated/{catalog}.xaml", UriKind.Relative)
            });
        using var view = new InspectorView(reader, "sqlite");
        view.Select(Table);
        Require(AutomationProperties.GetName(view) == "Inspector", "resource lookup");
        var fields = (Expander)view.FindName("Fields");
        fields.ApplyTemplate();
        Require(fields.Template.FindName("HeaderSite", fields) is System.Windows.Controls.Primitives.ToggleButton,
            "expander template");
        view.Select(null);
        Console.WriteLine("PASS inspector: compiled resources and unloaded component");
    }

    private async Task Check(MetadataReader reader)
    {
        using var model = new InspectionSession(reader, "sqlite");
        await model.SelectAsync(Table);
        await model.SelectAsync(Other);
        Require(calls == 0, "hidden");
        await model.SetVisibleAsync(true);
        await model.SelectAsync(Other);
        Require(calls == 1 && model.Columns?.Target == Other, "resume latest and deduplicate");
        var first = model.SelectAsync(Table with { Name = "slow" });
        await started.Task;
        await model.SetVisibleAsync(false);
        Require(delayedToken.IsCancellationRequested, "cancellation");
        await model.SelectAsync(Table);
        late.SetResult(new GetColumnsResponse());
        await first;
        Require(model.Columns == null && calls == 2, "late reply");
        await model.SetVisibleAsync(true);
        await model.SetPageAsync(true);
        var snapshot = model.Definition!;
        Require(snapshot.Source.Raw == Raw && snapshot.Source.SourceDetail == "fixture" &&
            !snapshot.Source.Exact && snapshot.Source.GeneratorVersion == "v7" &&
            snapshot.Display == "CREATE TABLE t (\n    id INT,\n    x TEXT\n)", "ABI and raw split");
        await model.SelectAsync(Other, true);
        Require(!model.Ddl && model.Columns?.Target == Other && model.Definition == null, "preview");
        await model.RestoreAsync();
        Require(model.Ddl && model.Definition?.Source.Target == Table && calls == 6, "restore");
        await model.SetPageAsync(false);
        Require(model.Columns?.Target == Table && calls == 7, "read again");
        await model.SelectAsync(Table with { Name = "big", Kind = MetadataKind.Trigger });
        Require(model.Definition?.Display.Length == 65537 &&
            model.Definition.Display == model.Definition.Source.Raw, "refused formatting");
        await model.SelectAsync(Table with { SessionId = "different" });
        Require(model.Columns == null && model.Definition == null && calls == 8, "foreign session");
        await model.SelectAsync(null);
        Require(model.Target == null && snapshot.Source.Raw == Raw, "disconnect");
        Console.WriteLine("PASS inspector: hidden, cancellation, identity, preview, restore, raw, ABI, fallback, disconnect");
    }

    private int Show(MetadataReader reader)
    {
        var app = new Application();
        using var display = new DisplayService(app, new(Language: "en"));
        using var view = new InspectorView(reader, "sqlite");
        var panel = new DockPanel();
        var window = new Window { Content = panel, Title = "Synthetic Inspector" };
        AutomationProperties.SetAutomationId(window, "qa.inspection");
        void Add(string id, Action run)
        {
            var button = new Button { Content = id };
            AutomationProperties.SetAutomationId(button, id);
            button.Click += (_, _) => run();
            DockPanel.SetDock(button, Dock.Top);
            panel.Children.Add(button);
        }
        Add("qa.preview", () => view.Select(Other, true));
        Add("qa.disconnect", () => view.Select(null));
        panel.Children.Add(view);
        view.Select(Table);
        view.SetVisible(true);
        app.Run(window);
        return calls == 4 ? 0 : 1;
    }

    private static void Require(bool condition, string step)
    {
        if (!condition) throw new InvalidOperationException(step);
    }

    public override AsyncUnaryCall<TResponse> AsyncUnaryCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request)
    {
        Interlocked.Increment(ref calls);
        async Task<TResponse> Reply()
        {
            object value;
            if (request is GetColumnsRequest columns)
            {
                Require(!columns.RequireNoTransaction && columns.Object.SessionId == Table.SessionId, "identity");
                if (columns.Object.Name == "slow")
                {
                    delayedToken = options.CancellationToken;
                    started.SetResult();
                    value = await late.Task;
                }
                else value = new GetColumnsResponse
                {
                    Columns = { new ColumnMeta { Name = "id", Type = new() { OriginalTypeName = "INT" } },
                        new ColumnMeta { Name = "x", Type = new() { OriginalTypeName = "TEXT" } } }
                };
            }
            else if (request is GetDdlRequest ddl)
            {
                Require(ddl.Object.Catalog == "main", "catalog");
                value = new GetDdlResponse { Source = DdlSource.Synthesized, SourceDetail = "fixture",
                    GeneratorVersion = "v7", Ddl = ddl.Object.Name == "big" ? new string('x', 65537) : Raw };
            }
            else throw new InvalidOperationException();
            return (TResponse)value;
        }
        return new(Reply(), Task.FromResult(new Grpc.Core.Metadata()), () => Status.DefaultSuccess, () => new(), () => { });
    }

    public override TResponse BlockingUnaryCall<TRequest, TResponse>(Method<TRequest, TResponse> method,
        string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
    public override AsyncClientStreamingCall<TRequest, TResponse> AsyncClientStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
    public override AsyncServerStreamingCall<TResponse> AsyncServerStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options, TRequest request) => throw new NotSupportedException();
    public override AsyncDuplexStreamingCall<TRequest, TResponse> AsyncDuplexStreamingCall<TRequest, TResponse>(
        Method<TRequest, TResponse> method, string? host, CallOptions options) => throw new NotSupportedException();
}
