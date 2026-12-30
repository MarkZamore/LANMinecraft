// QA only. Invoke the real 558 constructors and the same visual renderer as
// MeasureLayout. No launcher startup, user tree, network or acceptance handlers.
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Minecraft;

internal static class CaptureDialogs
{
    private const BindingFlags Static = BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic;
    private static readonly Assembly Launcher = typeof(MainWindow).Assembly;
    private static object? Tool(string method, params object[] args) =>
        typeof(Program).GetMethod(method, Static)!.Invoke(null,args);
    private static Type Get(string name) => Launcher.GetType("Minecraft." + name, true)!;
    private static Window Create(string name, params object?[] args) =>
        (Window)Get(name + "Dialog").GetConstructors(BindingFlags.Instance | BindingFlags.NonPublic)
            .Single().Invoke(args);

    private static IEnumerable<(string Name,Window Window)> Cases()
    {
        yield return ("notice", Create("Notice", "Не удалось проверить обновления", "Проверьте подключение к интернету."));
        yield return ("preset", Create("ControlsPresetConfirmation"));
        yield return ("build", Create("BuildRemovalConfirmation", "All The Mods 10"));
        var personal = Create("BuildRemovalConfirmation", "Личная сборка");
        personal.GetType().GetMethod("Configure", BindingFlags.Instance | BindingFlags.NonPublic)!
            .Invoke(personal, ["Личная сборка", true, true, true, true]);
        yield return ("personal", personal);
        var world = Create("WorldRemovalConfirmation");
        ((TextBlock)world.FindName("QuestionText")).Text = "Вы точно хотите удалить мир «Мой мир»?";
        yield return ("world", world);
        yield return ("batch",Create("RemovalBatchConfirmation", 4, 7));
        yield return ("receive-pack", Create("PackTransferConfirmation", "Игрок", "Личная сборка", 7340032L));
        var inbound = (Window)Get("WorldTransferConfirmationDialog").GetMethod("Prepared", Static)!.Invoke(null,null)!;
        ((TextBlock)inbound.FindName("ExplanationText")).Text = "Игрок передаёт вам мир «Мой мир», примерно 7 МиБ.";
        yield return ("receive-world", inbound);
    }

    [STAThread]
    private static void Main(string[] args)
    {
        var repo = Path.GetFullPath(args[0]);
        if (args[1] == "--order")
        {
            // Match CatalogPack.BuildTree. Export row numbers, including ties,
            // without recreating the comparison inside the Rust exporter.
            var order = new SortedDictionary<string, int[]>(StringComparer.Ordinal);
            foreach (var path in Directory.EnumerateFiles(Path.Combine(repo, "Program", "LibrarySeed"), "*.zip"))
            {
                using var archive = System.IO.Compression.ZipFile.OpenRead(path);
                using var stream = archive.GetEntry("library.json")!.Open();
                using var json = JsonDocument.Parse(stream);
                order[Path.GetFileName(path)] = json.RootElement.GetProperty("mods").EnumerateArray()
                    .Select((item, row) => (row, name: item.GetProperty("name").GetString()))
                    .OrderBy(item => item.name, StringComparer.CurrentCultureIgnoreCase)
                    .Select(item => item.row).ToArray();
            }
            Console.WriteLine(JsonSerializer.Serialize(order));
            return;
        }
        var output = Path.GetFullPath(args[1]);
        var runs = Path.Combine(repo, "artifacts", "agent-runs");
        var relative = Path.GetRelativePath(runs, output).Split(Path.DirectorySeparatorChar);
        if (relative.Length < 3 || !output.StartsWith(runs + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase)
            || !File.Exists(Path.Combine(runs, relative[0], "RUN.json")) || Directory.Exists(output))
            throw new ArgumentException("Use a new output folder inside an agent run.");
        for (var info = new DirectoryInfo(output); info is not null && info.FullName != repo; info = info.Parent)
            if (info.Exists && info.Attributes.HasFlag(FileAttributes.ReparsePoint)) throw new IOException("Reparse point.");
        var version = Launcher.GetCustomAttribute<AssemblyInformationalVersionAttribute>()!.InformationalVersion;
        if (!version.StartsWith("1.0.558+372cbd9d089d06115a3a694cadefa9b008fc080b",StringComparison.Ordinal))
            throw new ArgumentException("Expected the tagged 558 assembly.");
        RenderOptions.ProcessRenderMode = System.Windows.Interop.RenderMode.SoftwareOnly;
        Get("BootstrapLaunchContext").GetMethod("InitializeTestComponentsFromEnvironment", Static)!.Invoke(null, null);
        typeof(Program).GetField("Repository", Static)!.SetValue(null,repo);
        var resources = ((Window)Tool("LoadWindow")!).Resources;
        var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
        app.Resources.MergedDictionaries.Add(resources);
        var results = new List<object>();
        Directory.CreateDirectory(output);
        foreach (var scale in new[] {1d, 1.25d, 1.5d, 2d})
        foreach (var (name, dialog) in Cases())
        {
            var content = (FrameworkElement)dialog.Content;
            VisualTreeHelper.SetRootDpi(dialog, new DpiScale(scale,scale));
            VisualTreeHelper.SetRootDpi(content, new DpiScale(scale,scale));
            content.Measure(new Size(double.PositiveInfinity,double.PositiveInfinity));
            var size = content.DesiredSize;
            content.Arrange(new Rect(new Point(),size));
            content.UpdateLayout();
            var id = name + "-" + scale.ToString("0.##",CultureInfo.InvariantCulture) + "x";
            var path = Path.Combine(output,id+".png");
            Tool("Render", dialog, path, size.Width, size.Height, scale);
            results.Add(new {id, scale, size.Width, size.Height, sha256=Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path)))});
            dialog.Close();
        }
        File.WriteAllText(Path.Combine(output,"dialogs.json"), JsonSerializer.Serialize(new {version,results}));
        Console.WriteLine($"{results.Count} offscreen 558 dialogs");
        app.Shutdown();
    }
}
