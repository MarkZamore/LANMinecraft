package lanminecraft.qa.world;

import java.io.File;
import java.io.OutputStream;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.BasicFileAttributes;
import java.security.MessageDigest;
import java.time.Instant;
import java.util.Arrays;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;

/**
 * QA-only Java 8 premain. A Rust test owns both JVMs and the disposable world.
 * First pass creates it. Pass two requires the hash taken AFTER JVM one exited.
 * No transformer, LAN publication, Steam actions, window control or OS input.
 */
public final class Forge112WorldQa {
    private static final String PROP = "lanminecraft.worldqa.";
    private static final String MC = "net.minecraft.client.Minecraft";
    private static final String PACK = "Nuclear Tech Reborn";
    private static final Class<?>[] NONE = new Class<?>[0];
    private final Forge112TickBridge ticks = new Forge112TickBridge();
    private final Path game, saves, world;
    private final OutputStream evidence;
    private final String name, expected;
    private Object client;
    private ClassLoader loader;
    private volatile boolean ownsClient;
    private String step = "start";

    private Forge112WorldQa() throws Exception {
        String suffix = System.getProperty(PROP + "worldSuffix", "");
        expected = System.getProperty(PROP + "reopenLevelSha256", "");
        require("1.12.2".equals(System.getProperty(PROP + "minecraftVersion")), "Wrong version");
        require(suffix.matches("[a-zA-Z0-9_-]{0,16}"), "Invalid suffix");
        require(expected.isEmpty() || expected.matches("[a-f0-9]{64}"), "Invalid post-exit hash");
        name = "LanMcWorldQa112" + suffix;
        Path run = directory(path("run"));
        require(run.endsWith("artifacts/agent-runs/rust-migration")
                && Files.isRegularFile(run.resolve("RUN.json"), LinkOption.NOFOLLOW_LINKS), "Missing QA run");
        Path runtime = directory(run.resolve("runtime"));
        Path installation = directory(runtime.resolve("Игра QA"));
        Path marker = installation.resolve(".runtime-qa");
        require(Files.isRegularFile(marker, LinkOption.NOFOLLOW_LINKS) && Files.size(marker) == 13
                && Arrays.equals(Files.readAllBytes(marker), "lm-runtime-qa".getBytes(StandardCharsets.UTF_8)),
                "Wrong QA installation");
        Path minecraft = directory(installation.resolve("Minecraft"));
        game = path("game");
        Path instances = directory(directory(minecraft.resolve("Personal")).resolve("Instances"));
        require(game.equals(directory(instances.resolve(PACK))), "Wrong instance");
        saves = directory(directory(minecraft.resolve("Worlds")).resolve(PACK));
        world = saves.resolve(name);
        Path area = directory(directory(runtime.resolve("qa-agents")).resolve("forge112"));
        Path dir = area.resolve(expected.isEmpty() ? "1.12.2-first" : "1.12.2-reopen");
        require(dir.equals(path("evidence")), "Wrong evidence path");
        if (Files.notExists(dir, LinkOption.NOFOLLOW_LINKS)) Files.createDirectory(dir);
        evidence = Files.newOutputStream(directory(dir).resolve("world-qa.jsonl"),
                StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE);
    }

    public static void premain(String ignored, Instrumentation instrumentation) throws Exception {
        Forge112WorldQa test = new Forge112WorldQa();
        Thread worker = new Thread(() -> test.run(instrumentation), "World-QA-Forge112");
        worker.setDaemon(true);
        worker.start();
    }

    private void run(Instrumentation instrumentation) {
        try {
            event("started", "");
            verifySaves();
            step = "client-loop";
            await(300, () -> findClient(instrumentation));
            verifyGame();
            ownsClient = true;
            step = "client-tick";
            scheduled(client, () -> { ticks.register(loader); return null; });
            step = "title";
            await(180, () -> ticks.next(this::titleReady));
            event("title", "");
            step = expected.isEmpty() ? "create" : "reopen";
            ticks.next(() -> { openWorld(); return null; });
            step = "join";
            await(150, () -> ticks.next(() -> field(client, "field_71439_g") != null
                    && field(client, "field_71441_e") != null && server() != null));
            int dimension = ticks.next(() -> ((Number) field(field(client, "field_71439_g"), "field_71093_bK")).intValue());
            Object server = ticks.next(this::server);
            scheduled(server, () -> { checkWorld(server); return null; });
            String fields = ",\"mode\":\"SURVIVAL\",\"commands\":false,\"published\":false,\"playerDimension\":" + dimension;
            if (expected.isEmpty()) event("world_created", fields);
            else event("world_reopened", fields + ",\"verifiedInputLevelDatSha256\":\"" + expected + "\"");

            step = "server-save";
            Thread.sleep(2500);
            verifySaves();
            require(ticks.next(() -> field(client, "field_71439_g") != null && server() == server),
                    "Lost local session");
            scheduled(server, () -> {
                checkWorld(server);
                call(call(server, "func_184103_al", NONE), "func_72389_g", NONE);
                return call(server, "func_71267_a", new Class<?>[] {boolean.class}, false);
            });
            step = "saved-level";
            byte[] level = readLevel();
            event("world_saved", ",\"levelDatSha256\":\"" + hash(level) + "\",\"levelDatBytes\":" + level.length);
            step = "exit";
            // Write the last token on the same tick, before the main loop can
            // end. Rust separately verifies the process exit and closed files.
            ticks.next(() -> {
                call(client, "func_71400_g", NONE);
                event("complete", ",\"worldSaved\":true,\"worldReopened\":" + !expected.isEmpty());
                return null;
            });
        } catch (Throwable failure) {
            Throwable cause = failure;
            while (cause.getCause() != null && cause.getCause() != cause) cause = cause.getCause();
            try {
                event("failure", ",\"step\":\"" + step + "\",\"type\":\""
                        + cause.getClass().getSimpleName().replaceAll("[^a-zA-Z0-9_$]", "_") + "\"");
            } catch (Exception ignored) { }
            if (ownsClient) try {
                scheduled(client, () -> call(client, "func_71400_g", NONE));
            } catch (Exception ignored) { }
        } finally {
            try { evidence.close(); } catch (Exception ignored) { }
        }
    }

    private boolean findClient(Instrumentation instrumentation) throws Exception {
        // Do not resolve Minecraft signatures while Forge is loading classes.
        for (StackTraceElement[] stack : Thread.getAllStackTraces().values()) {
            for (StackTraceElement frame : stack) {
                if (!MC.equals(frame.getClassName()) || !"func_71411_J".equals(frame.getMethodName())) continue;
                for (Class<?> type : instrumentation.getAllLoadedClasses()) {
                    if (!MC.equals(type.getName())) continue;
                    client = type.getMethod("func_71410_x").invoke(null);
                    loader = type.getClassLoader();
                    return client != null;
                }
            }
        }
        return false;
    }

    private void verifyGame() throws Exception {
        require(((File) field(client, "field_71412_D")).toPath().toRealPath().equals(game), "Game path changed");
    }

    private boolean titleReady() throws Exception {
        verifyGame();
        Object menu = field(client, "field_71462_r");
        return menu != null && (type("net.minecraft.client.gui.GuiMainMenu").isInstance(menu)
                || menu.getClass().getName().startsWith("lumien.custommainmenu.gui.GuiCustom"))
                && field(client, "field_71439_g") == null && server() == null;
    }

    private void openWorld() throws Exception {
        verifySaves();
        require(titleReady(), "Expected title");
        Class<?> settings = type("net.minecraft.world.WorldSettings");
        Object initial = null;
        if (expected.isEmpty()) {
            require(Files.notExists(world, LinkOption.NOFOLLOW_LINKS), "QA world already exists");
            Class<?> mode = type("net.minecraft.world.GameType");
            Class<?> terrain = type("net.minecraft.world.WorldType");
            initial = settings.getConstructor(long.class, mode, boolean.class, boolean.class, terrain)
                    .newInstance(10991L, mode.getField("SURVIVAL").get(null), true, false,
                            terrain.getField("field_77137_b").get(null));
        } else {
            require(expected.equals(hash(readLevel())), "Changed QA world");
        }
        call(client, "func_71371_a", new Class<?>[] {String.class, String.class, settings}, name, name, initial);
    }

    private void checkWorld(Object server) throws Exception {
        require(Boolean.FALSE.equals(call(server, "func_71344_c", NONE)), "Expected private world");
        Object overworld = call(server, "func_71218_a", new Class<?>[] {int.class}, 0);
        Object data = call(overworld, "func_72912_H", NONE);
        require(name.equals(call(data, "func_76065_j", NONE)), "Unexpected level name");
        require(Boolean.FALSE.equals(call(data, "func_76086_u", NONE))
                && "SURVIVAL".equals(((Enum<?>) call(data, "func_76077_q", NONE)).name()), "Unexpected game mode");
    }

    private void verifySaves() throws Exception {
        require(Files.isSameFile(game.resolve("saves"), directory(saves)), "Wrong saves junction");
    }

    private byte[] readLevel() throws Exception {
        verifySaves();
        Path level = directory(world).resolve("level.dat");
        require(level.equals(level.toRealPath())
                && Files.isRegularFile(level, LinkOption.NOFOLLOW_LINKS)
                && Files.size(level) <= 16 * 1024 * 1024, "Invalid level.dat");
        byte[] bytes = Files.readAllBytes(level);
        require(bytes.length > 10 && bytes[0] == 31 && (bytes[1] & 255) == 139, "Expected gzip level.dat");
        return bytes;
    }

    private static String hash(byte[] bytes) throws Exception {
        StringBuilder result = new StringBuilder(64);
        for (byte b : MessageDigest.getInstance("SHA-256").digest(bytes)) result.append(String.format("%02x", b & 255));
        return result.toString();
    }

    private static <T> T scheduled(Object owner, Callable<T> operation) throws Exception {
        CompletableFuture<T> result = new CompletableFuture<>();
        Runnable task = () -> {
            try { result.complete(operation.call()); }
            catch (Throwable failure) { result.completeExceptionally(failure); }
        };
        call(owner, "func_152344_a", new Class<?>[] {Runnable.class}, task);
        return result.get(120, TimeUnit.SECONDS);
    }

    private void await(int seconds, Callable<Boolean> ready) throws Exception {
        long start = System.nanoTime();
        do {
            if (ready.call()) return;
            Thread.sleep(250);
        } while (System.nanoTime() - start < TimeUnit.SECONDS.toNanos(seconds));
        throw new IllegalStateException("Timed out at " + step);
    }

    private Class<?> type(String name) throws ClassNotFoundException { return Class.forName(name, false, loader); }
    private Object server() throws Exception { return call(client, "func_71401_C", NONE); }
    private static Path path(String key) {
        Path path = Paths.get(System.getProperty(PROP + key));
        require(path.isAbsolute() && path.equals(path.normalize()), "Invalid QA path");
        return path;
    }

    private static Path directory(Path path) throws Exception {
        BasicFileAttributes attr = Files.readAttributes(path, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        require(attr.isDirectory() && !attr.isOther() && !attr.isSymbolicLink()
                && path.equals(path.toRealPath()), "Unexpected directory redirect");
        return path;
    }

    private static Object field(Object target, String name) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(target);
            } catch (NoSuchFieldException ignored) { }
        }
        throw new NoSuchFieldException(name);
    }

    private static Object call(Object target, String name, Class<?>[] types, Object... arguments) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Method m = c.getDeclaredMethod(name, types);
                m.setAccessible(true);
                return m.invoke(target, arguments);
            } catch (NoSuchMethodException ignored) { }
        }
        throw new NoSuchMethodException(name);
    }

    private void event(String kind, String details) throws Exception {
        String line = "{\"kind\":\"" + kind + "\",\"world\":\"" + name
                + "\",\"minecraft\":\"1.12.2\",\"utc\":\"" + Instant.now() + "\"" + details + "}\n";
        evidence.write(line.getBytes(StandardCharsets.UTF_8));
        evidence.flush();
    }

    private static void require(boolean ok, String message) {
        if (!ok) throw new IllegalStateException(message);
    }
}
