using System.Globalization;
using System.IO;
using System.Net.Http;
using System.Text.Json.Nodes;
using CmlLib.Core;

namespace Minecraft;

/// <summary>Builds the client profile from the same Fabric Maven metadata used by Fabric Meta.</summary>
internal static class FabricMavenProfile
{
    private const string Maven = "https://maven.fabricmc.net/";
    private static readonly DateTimeOffset MappingCheckCutoff = new(2025, 10, 1, 0, 0, 0, TimeSpan.Zero);
    private static readonly DateTimeOffset Java17Cutoff = new(2021, 11, 16, 17, 4, 48, TimeSpan.Zero);

    public static async Task<string> BuildAsync(HttpClient http, MinecraftPath path, string game, string loader,
        CancellationToken token)
    {
        ValidateVersion(game);
        ValidateVersion(loader);
        await using var baseFile = File.OpenRead(Path.Combine(path.Versions, game, game + ".json"));
        var vanilla = await JsonNode.ParseAsync(baseFile, cancellationToken: token);
        if (vanilla?["id"]?.GetValue<string>() != game || vanilla["downloads"] is not JsonObject downloads ||
            !DateTimeOffset.TryParse(vanilla["releaseTime"]?.GetValue<string>(), CultureInfo.InvariantCulture,
                DateTimeStyles.None, out var releaseTime))
            throw new InvalidDataException("Minecraft metadata is incomplete for the Fabric Maven fallback.");

        // Fabric Meta uses the published mappings to detect unobfuscated modern games.
        var intermediary = releaseTime < MappingCheckCutoff || downloads.ContainsKey("client_mappings") ||
            downloads.ContainsKey("server_mappings");
        var escapedLoader = Uri.EscapeDataString(loader);
        await using var metadata = await http.GetStreamAsync(
            $"{Maven}net/fabricmc/fabric-loader/{escapedLoader}/fabric-loader-{escapedLoader}.json", token);
        var launcherMeta = await JsonNode.ParseAsync(metadata, cancellationToken: token);
        if (launcherMeta?["libraries"] is not JsonObject libraries || libraries["common"] is not JsonArray common)
            throw new InvalidDataException("Fabric Maven returned invalid launcher metadata.");
        var main = launcherMeta["mainClass"];
        var mainClass = (main is JsonObject sides ? sides["client"] : main)?.GetValue<string>();
        if (string.IsNullOrWhiteSpace(mainClass))
            throw new InvalidDataException("Fabric Maven metadata contains no client entry point.");

        var classpath = (JsonArray)common.DeepClone();
        if (intermediary)
        {
            var escapedGame = Uri.EscapeDataString(game);
            using var request = new HttpRequestMessage(HttpMethod.Head,
                $"{Maven}net/fabricmc/intermediary/{escapedGame}/intermediary-{escapedGame}.pom");
            using var response = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, token);
            response.EnsureSuccessStatusCode();
            classpath.Add(Library($"net.fabricmc:intermediary:{game}"));
        }
        classpath.Add(Library($"net.fabricmc:fabric-loader:{loader}"));
        if (libraries["client"] is JsonArray client)
            foreach (var library in client)
                classpath.Add(library?.DeepClone());

        var jvm = new JsonArray();
        if (releaseTime >= Java17Cutoff)
        {
            jvm.Add("-XX:+UnlockDiagnosticVMOptions");
            jvm.Add("-XX:-UseBASE64Intrinsics");
        }
        jvm.Add("-DFabricMcEmu= net.minecraft.client.main.Main ");
        var time = DateTimeOffset.UtcNow.ToString("yyyy-MM-dd'T'HH:mm:sszzz", CultureInfo.InvariantCulture);
        return new JsonObject
        {
            ["id"] = $"fabric-loader-{loader}-{game}", ["inheritsFrom"] = game, ["mainClass"] = mainClass,
            ["releaseTime"] = time, ["time"] = time, ["type"] = "release", ["libraries"] = classpath,
            ["arguments"] = new JsonObject { ["game"] = new JsonArray(), ["jvm"] = jvm }
        }.ToJsonString();
    }

    private static JsonObject Library(string name) => new() { ["name"] = name, ["url"] = Maven };

    private static void ValidateVersion(string value)
    {
        if (string.IsNullOrWhiteSpace(value) || value is "." or ".." || value.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
            throw new InvalidDataException("Invalid Fabric version path segment.");
    }
}
