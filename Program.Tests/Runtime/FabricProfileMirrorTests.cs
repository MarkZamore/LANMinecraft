using System.Net;
using System.Security.Cryptography;
using System.Text.Json;
using CmlLib.Core;

namespace Minecraft.Tests;

public sealed class FabricProfileMirrorTests : IDisposable
{
    private readonly DirectoryInfo _directory = Directory.CreateTempSubdirectory("fabric-profile-");

    [Theory]
    [InlineData("26.3", "0.20.1", "695de1332871a6391b1ec11bba8e8e0da475a03715ed2790fbc470e191724d1e")]
    [InlineData("1.21.1", "0.19.5", "8906c593e0b2cc1a7312ba0771f2dbd96af7427a8fd08c3dd3ada3ca9c8e1c1b")]
    public async Task TlsFailureUsesTheExactOfficialProfile(string game, string loader, string officialSha256)
    {
        var path = new MinecraftPath(_directory.FullName);
        using var handler = new FabricMetaHandler();
        using var http = new HttpClient(handler);

        var id = await FabricLoaderProvider.InstallProfileAsync(http, path, game, loader,
            new Logger(Path.Combine(_directory.FullName, "runtime.log")), default);

        Assert.Equal($"fabric-loader-{loader}-{game}", id);
        Assert.Equal($"https://meta.fabricmc.net/v2/versions/loader/{game}/{loader}/profile/json",
            Assert.Single(handler.Requests).AbsoluteUri);
        using var resource = typeof(FabricLoaderProvider).Assembly.GetManifestResourceStream($"Minecraft.Fabric.{game}-{loader}.json")!;
        Assert.Equal(officialSha256, Convert.ToHexStringLower(SHA256.HashData(resource)));
        using var profile = JsonDocument.Parse(File.ReadAllText(Path.Combine(path.Versions, id, id + ".json")));
        Assert.Equal(id, profile.RootElement.GetProperty("id").GetString());
        Assert.Equal(game, profile.RootElement.GetProperty("inheritsFrom").GetString());
        Assert.Equal(game, profile.RootElement.GetProperty("jar").GetString());
        Assert.Contains(profile.RootElement.GetProperty("libraries").EnumerateArray(), library =>
            library.GetProperty("name").GetString() == $"net.fabricmc:fabric-loader:{loader}");
    }

    [Theory]
    [InlineData("1.14", "0.4.8+build.154", "2019-04-23T15:25:01+00:00", "", true, false)]
    [InlineData("1.21.11", "0.19.5", "2025-12-09T12:00:00+00:00", ",\"client_mappings\":{}", true, true)]
    [InlineData("26.2", "0.20.1", "2026-07-01T12:00:00+00:00", "", false, true)]
    public async Task UnbundledVersionUsesOfficialMavenAfterTlsFailure(string game, string loader,
        string releaseTime, string mappings, bool intermediary, bool java17)
    {
        var path = new MinecraftPath(_directory.FullName);
        var baseDirectory = Directory.CreateDirectory(Path.Combine(path.Versions, game));
        await File.WriteAllTextAsync(Path.Combine(baseDirectory.FullName, game + ".json"),
            $$"""{"id":"{{game}}","releaseTime":"{{releaseTime}}","downloads":{"client":{}{{mappings}}} }""");
        using var handler = new FabricMetaHandler(serveMaven: true);
        using var http = new HttpClient(handler);

        var id = await FabricLoaderProvider.InstallProfileAsync(http, path, game, loader,
            new Logger(Path.Combine(_directory.FullName, "runtime.log")), default);

        Assert.Equal($"fabric-loader-{loader}-{game}", id);
        var encodedLoader = Uri.EscapeDataString(loader);
        Assert.Equal($"https://maven.fabricmc.net/net/fabricmc/fabric-loader/{encodedLoader}/fabric-loader-{encodedLoader}.json",
            handler.Requests[1].AbsoluteUri);
        Assert.Equal(intermediary ? 3 : 2, handler.Requests.Count);
        if (intermediary)
            Assert.Equal($"https://maven.fabricmc.net/net/fabricmc/intermediary/{game}/intermediary-{game}.pom",
                handler.Requests[2].AbsoluteUri);
        using var profile = JsonDocument.Parse(File.ReadAllText(Path.Combine(path.Versions, id, id + ".json")));
        var root = profile.RootElement;
        Assert.Equal(game, root.GetProperty("jar").GetString());
        Assert.Equal("net.fabricmc.loader.impl.launch.knot.KnotClient", root.GetProperty("mainClass").GetString());
        var libraries = root.GetProperty("libraries").EnumerateArray().Select(row => row.GetProperty("name").GetString());
        Assert.Equal(intermediary
            ? ["fixture:common:1", $"net.fabricmc:intermediary:{game}", $"net.fabricmc:fabric-loader:{loader}", "fixture:client:1"]
            : new[] { "fixture:common:1", $"net.fabricmc:fabric-loader:{loader}", "fixture:client:1" }, libraries);
        var jvm = root.GetProperty("arguments").GetProperty("jvm").EnumerateArray().Select(arg => arg.GetString());
        Assert.Equal(java17, jvm.Contains("-XX:-UseBASE64Intrinsics"));
    }

    public void Dispose() => _directory.Delete(recursive: true);

    private sealed class FabricMetaHandler(bool serveMaven = false) : HttpMessageHandler
    {
        public List<Uri> Requests { get; } = [];

        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            Requests.Add(request.RequestUri!);
            if (serveMaven && request.RequestUri!.Host == "maven.fabricmc.net")
                return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
                {
                    Content = new StringContent("""
                        {"mainClass":{"client":"net.fabricmc.loader.impl.launch.knot.KnotClient"},
                         "libraries":{"common":[{"name":"fixture:common:1"}],"client":[{"name":"fixture:client:1"}]}}
                        """)
                });
            return Task.FromException<HttpResponseMessage>(
                new HttpRequestException(HttpRequestError.SecureConnectionError, "TLS handshake aborted."));
        }
    }
}
