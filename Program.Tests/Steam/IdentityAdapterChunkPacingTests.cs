using System.Diagnostics;
using System.IO.Compression;
using Minecraft;

namespace Minecraft.Tests;

public sealed class IdentityAdapterChunkPacingTests : IDisposable
{
    private readonly string _root = Path.Combine(
        Path.GetTempPath(), $"minecraft-chunk-delivery-{Guid.NewGuid():N}");

    public void Dispose()
    {
        TempTree.Delete(_root);
    }

    [Fact]
    public void Forge1201_UsesNativeChunkDeliveryWithPerPlayerDistance()
    {
        var runtimeRoot = Path.Combine(_root, "runtime");
        var mappingsRoot = Path.Combine(runtimeRoot, "libraries", "de", "oceanlabs", "mcp", "1.20.1");
        var gameDirectory = Path.Combine(_root, "game");
        Directory.CreateDirectory(mappingsRoot);
        Directory.CreateDirectory(gameDirectory);
        File.WriteAllText(Path.Combine(mappingsRoot, "forge-test-mappings-merged.txt"), Forge1201Mappings);
        var clientJar = Path.Combine(runtimeRoot, "client.jar");
        using (var archive = ZipFile.Open(clientJar, ZipArchiveMode.Create))
        {
            archive.CreateEntry("net/minecraft/server/level/ChunkMap.class");
            archive.CreateEntry("com/mojang/authlib/yggdrasil/YggdrasilMinecraftSessionService.class");
            archive.CreateEntry("com/mojang/authlib/GameProfile.class");
        }

        var descriptor = new PackRuntimeDescriptor(
            1, "1.20.1", new PackLoaderDescriptor(PackLoaderKind.Forge, "47.4.29"), "client.jar", "fixture");
        var runtime = new PreparedRuntime(runtimeRoot, "1.20.1-forge-47.4.29",
            Path.Combine(runtimeRoot, "java.exe"), clientJar, descriptor);
        var properties = new IdentityAdapterMappingService(new AppPaths(_root)).Build(runtime, gameDirectory).Properties;

        Assert.Equal("true", properties["perPlayerChunksEnabled"]);
        Assert.Equal("playerLoadedChunk,a", properties["playerLoadedChunkMethods"]);
        Assert.Equal("viewDistance,O", properties["chunkViewDistanceFields"]);
        Assert.Equal("viewDistance,c", properties["clientViewDistanceMethods"]);
        foreach (var property in new[]
        {
            "chunkPacingEnabled", "chunkBackpressureEnabled",
            "chunkMapTickMethods", "chunkMapTickDescriptors", "untrackChunkMethods", "untrackChunkDescriptors",
            "playerLatencyFields", "chunkBackpressureListenerClasses", "chunkBackpressureConnectionClasses",
            "chunkPlayerListenerFields", "chunkListenerConnectionFields", "chunkConnectionChannelFields",
            "chunkMemoryConnectionMethods"
        })
        {
            Assert.False(properties.ContainsKey(property), $"Unexpected launcher chunk delivery property {property}.");
        }
    }

    [Fact]
    public async Task NativeDelivery_HandsOverEveryOfferedChunkWithoutALauncherQueue()
    {
        var common = Path.GetDirectoryName(ComponentTestFiles.SourcePath(
            "Program", "IdentityAdapters", "Common", "PortablePerPlayerChunksHooks.java"))!;
        var classes = Path.Combine(_root, "chunk-probes");
        Directory.CreateDirectory(classes);
        var asm = string.Join(Path.PathSeparator, Path.Combine(common, "lib", "asm-9.8.jar"),
            Path.Combine(common, "lib", "asm-tree-9.8.jar"));
        var classpath = classes + Path.PathSeparator + asm;
        await RunJava("javac", "-J-Xmx128m", "--release", "17", "-cp", asm, "-d", classes,
            Path.Combine(common, "PortableIdentityReflection.java"),
            Path.Combine(common, "PortableLanAutoPublishHooks.java"),
            Path.Combine(common, "PortablePerPlayerChunksHooks.java"),
            Path.Combine(common, "PortablePerPlayerChunksTransformer.java"),
            RepositoryFile("Program.Tests", "Fixtures", "ChunkDelivery", "CallbackInfo.java"),
            RepositoryFile("Program.Tests", "Fixtures", "ChunkPacingDistanceProbe.java"),
            RepositoryFile("Program.Tests", "Fixtures", "ChunkBackpressureProbe.java"));

        var stalled = await RunJava("java", "-Xmx128m", "-Xverify:all", "-cp", classpath,
            "ChunkBackpressureProbe", "legacy");
        Assert.Contains("CHUNK_HANDOFF_PASSED mode=legacy nativeView=12 offered=453 held=453 handed=0", stalled);
        var native = await RunJava("java", "-Xmx128m", "-Xverify:all", "-cp", classpath,
            "ChunkBackpressureProbe", "native");
        Assert.Contains("CHUNK_HANDOFF_PASSED mode=native nativeView=12 offered=453 held=0 handed=453", native);

        foreach (var mode in new[] { "normal", "reflection-miss" })
        {
            var output = await RunJava("java", "-Xmx128m", "-Xverify:all", "-cp", classpath,
                "ChunkPacingDistanceProbe", mode);
            Assert.Contains($"NATIVE_CHUNK_DISTANCE_PASSED mode={mode} nativeView=32 offered=4225 handed=4225", output);
        }
        var deferred = await RunJava("java", "-Xmx128m", "-Xverify:all", "-cp", classpath,
            "ChunkPacingDistanceProbe", "deferred-send");
        Assert.Contains("DEFERRED_SEND_PASSED", deferred);
    }

    private static async Task<string> RunJava(string tool, params string[] arguments)
    {
        var jdk = Environment.GetEnvironmentVariable("JAVA_HOME");
        var start = new ProcessStartInfo(string.IsNullOrWhiteSpace(jdk)
            ? tool + ".exe"
            : Path.Combine(jdk, "bin", tool + ".exe"))
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true
        };
        foreach (var argument in arguments) start.ArgumentList.Add(argument);
        using var process = Process.Start(start)!;
        var stdout = process.StandardOutput.ReadToEndAsync();
        var stderr = process.StandardError.ReadToEndAsync();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        try
        {
            await process.WaitForExitAsync(timeout.Token);
        }
        catch (OperationCanceledException)
        {
            process.Kill(entireProcessTree: true);
            throw;
        }
        var output = await stdout + await stderr;
        Assert.True(process.ExitCode == 0, output);
        return output;
    }

    private static string RepositoryFile(params string[] relativeParts)
    {
        var current = new DirectoryInfo(AppContext.BaseDirectory);
        while (current is not null)
        {
            var candidate = relativeParts.Aggregate(current.FullName, Path.Combine);
            if (File.Exists(candidate)) return candidate;
            current = current.Parent;
        }
        throw new FileNotFoundException($"Repository file was not found: {Path.Combine(relativeParts)}");
    }

    // The Forge 1.20.1 chunk and connection mappings that previously enabled the custom queue.
    private static readonly string Forge1201Mappings = string.Join('\n', new[]
    {
        "tsrg2 obf mojmap",
        "ahr net/minecraft/server/level/ChunkMap",
        "\tO viewDistance",
        "\ta (Laig;)V move",
        "\ta (Laig;Z)V updatePlayerStatus",
        "\ta (Laig;Lorg/apache/commons/lang3/mutable/MutableObject;Ldei;)V playerLoadedChunk",
        "\ta (I)V setViewDistance",
        "\tb ()V tick",
        "ahr$b net/minecraft/server/level/ChunkMap$TrackedEntity",
        "\ta (Laig;)V removePlayer",
        "\tb (Laig;)V updatePlayer",
        "aig net/minecraft/server/level/ServerPlayer",
        "\tc connection",
        "\te latency",
        "\ta (Lzl;)V updateOptions",
        "\tx ()Laif; serverLevel",
        "\tc (Lclt;)V untrackChunk",
        "zl net/minecraft/network/protocol/game/ServerboundClientInformationPacket",
        "\tc ()I viewDistance",
        "bfj net/minecraft/world/entity/Entity",
        "\tct ()Ljava/util/UUID; getUUID",
        "\tdk ()Lclt; chunkPosition",
        "aif net/minecraft/server/level/ServerLevel",
        "\tk ()Laid; getChunkSource",
        "aid net/minecraft/server/level/ServerChunkCache",
        "\ta (I)V setViewDistance",
        "\ta chunkMap",
        "clt net/minecraft/world/level/ChunkPos",
        "\te x",
        "\tf z",
        "ddx net/minecraft/world/level/chunk/ChunkAccess",
        "\tf ()Lclt; getPos",
        "dei net/minecraft/world/level/chunk/LevelChunk",
        "aiy net/minecraft/server/network/ServerGamePacketListenerImpl",
        "\th connection",
        "sf net/minecraft/network/Connection",
        "\tm channel",
        "\td ()Z isMemoryConnection",
    });
}
