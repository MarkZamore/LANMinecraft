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

    public void Dispose() => _directory.Delete(recursive: true);

    private sealed class FabricMetaHandler : HttpMessageHandler
    {
        public List<Uri> Requests { get; } = [];

        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            Requests.Add(request.RequestUri!);
            return Task.FromException<HttpResponseMessage>(
                new HttpRequestException(HttpRequestError.SecureConnectionError, "TLS handshake aborted."));
        }
    }
}
