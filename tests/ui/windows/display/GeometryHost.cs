using System;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Threading;
using Sqarvo.Desktop.Display;
using Sqarvo.Desktop.Views;

// shell.window: native state and persisted restoration only. No screenshots or style comparisons.
internal static class GeometryHost
{
    [STAThread]
    private static int Main()
    {
        var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
        app.Startup += async (_, _) =>
        {
            try
            {
                var fixture = new GeometryFixture();
                var first = await fixture.ReadAsync();
                using var display = new DisplayService(app, first.Display);
                var original = new MainWindow(display, first);
                original.Show();
                await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                original.WindowState = WindowState.Maximized;
                await CloseAsync(original);
                var saved = await fixture.ReadAsync();
                if (saved.Geometry is not { Maximized: true, Width: > 0, Height: > 0 })
                    throw new InvalidOperationException("No normal bounds recorded");
                var next = new MainWindow(display, saved);
                next.Show();
                await Dispatcher.Yield(DispatcherPriority.ApplicationIdle);
                if (next.WindowState != WindowState.Maximized)
                    throw new InvalidOperationException("Not maximized on second start");
                next.WindowState = WindowState.Normal;
                await CloseAsync(next);
                var final = await fixture.ReadAsync();
                if (final.Geometry is not { Maximized: false, Width: > 0, Height: > 0 })
                    throw new InvalidOperationException("Normal state lost");
                Console.WriteLine("UI TEST: PASS\nPassed: 1\nFailed: 0\nSkipped: 0");
                app.Shutdown(0);
            }
            catch (Exception e)
            {
                Console.Error.WriteLine($"UI TEST: FAIL\nTest: shell.window | Step: geometry | Actual: {e.GetType().Name} {e.Message}");
                app.Shutdown(1);
            }
        };
        return app.Run();
    }

    private static async Task CloseAsync(Window window)
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        window.Closed += (_, _) => done.TrySetResult();
        window.Close();
        await done.Task.WaitAsync(TimeSpan.FromSeconds(15));
    }
}
