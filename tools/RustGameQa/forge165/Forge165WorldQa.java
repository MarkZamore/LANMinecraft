package lanminecraft.qa;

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
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.concurrent.TimeUnit;

/** Test-only, one process per pass. No transformer, user input or multiplayer actions. */
public final class Forge165WorldQa {
    private static final String PREFIX = "lanminecraft.worldqa.";
    private static final String MC = "net.minecraft.client.Minecraft";
    private static final String GUI = "net.minecraft.client.gui.screen.";
    private static final String UPDATE_SCREEN = "xaero.common.gui.GuiWidgetUpdateAll";
    private static final String MINIMAP_SHA256 =
            "2b584c994d9a04280f9bdb103a58099c14da3461c6f023355e385cce701a5322";
    private static final String SKYBLOCK =
            "de.melanx.skyblockbuilder.world.dimensions.overworld.SkyblockOverworldChunkGenerator";
    private static final Class<?>[] NONE = {};

    private final Path game;
    private final Path saves;
    private final Path world;
    private final String name;
    private final String reopen;
    private final OutputStream report;
    private Object client;
    private ClassLoader loader;
    private volatile boolean ownsClient;
    private boolean declinedUpdate;
    private String phase = "startup";

    public static void premain(String ignored, Instrumentation instrumentation) throws Exception {
        Forge165WorldQa agent = new Forge165WorldQa();
        Thread worker = new Thread(() -> agent.run(instrumentation), "Forge165-local-world-QA");
        worker.setDaemon(true);
        worker.start();
    }

    private Forge165WorldQa() throws Exception {
        Path run = argument("run");
        require(run.endsWith("artifacts/agent-runs/rust-migration"), "wrong QA root");
        directory(run);
        file(run.resolve("RUN.json"), 1024 * 1024);
        Path runtime = directory(run, "runtime");
        Path installation = directory(runtime, "Игра QA");
        Path marker = file(installation.resolve(".runtime-qa"), 64);
        require(Arrays.equals(Files.readAllBytes(marker), "lm-runtime-qa".getBytes(StandardCharsets.US_ASCII)),
                "missing owner");
        require("1.16.5".equals(System.getProperty(PREFIX + "minecraftVersion")), "wrong version");
        Path minecraft = directory(installation, "Minecraft");
        game = directory(minecraft, "Personal", "Instances", "All in One");
        require(game.equals(argument("game")), "wrong instance");
        saves = directory(minecraft, "Worlds", "All in One");
        String suffix = System.getProperty(PREFIX + "worldSuffix", "");
        require(suffix.matches("[A-Za-z0-9_-]{0,16}"), "invalid suffix");
        name = "LanMcWorldQa165" + suffix;
        world = saves.resolve(name);
        reopen = System.getProperty(PREFIX + "reopenLevelSha256", "");
        require(reopen.isEmpty() || reopen.matches("[0-9a-f]{64}"), "invalid level hash");
        Path evidence = directory(runtime, "qa-agents", "forge165")
                .resolve(reopen.isEmpty() ? "1.16.5-first" : "1.16.5-reopen");
        require(evidence.equals(argument("evidence")), "wrong evidence directory");
        if (Files.notExists(evidence, LinkOption.NOFOLLOW_LINKS)) Files.createDirectory(evidence);
        directory(evidence);
        report = Files.newOutputStream(evidence.resolve("world-qa.jsonl"),
                StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE);
    }

    private static Path argument(String key) {
        Path path = Paths.get(System.getProperty(PREFIX + key));
        require(path.isAbsolute() && path.normalize().equals(path), "invalid QA path");
        return path;
    }

    private static Path directory(Path root, String... names) throws Exception {
        if (names.length == 0) checkDirectory(root);
        for (String name : names) {
            root = root.resolve(name);
            checkDirectory(root);
        }
        return root;
    }

    private static void checkDirectory(Path path) throws Exception {
        BasicFileAttributes info = Files.readAttributes(path, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        require(info.isDirectory() && !info.isOther() && !info.isSymbolicLink()
                && path.toRealPath().equals(path), "unexpected directory redirect");
    }

    private static Path file(Path path, long limit) throws Exception {
        BasicFileAttributes info = Files.readAttributes(path, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        require(info.isRegularFile() && !info.isOther() && info.size() > 0 && info.size() <= limit,
                "expected a bounded regular file");
        return path;
    }

    private void verifySaves() throws Exception {
        require(Files.isSameFile(game.resolve("saves"), directory(saves)), "wrong saves target");
    }

    private String levelHash() throws Exception {
        verifySaves();
        return sha256(file(directory(world).resolve("level.dat"), 16 * 1024 * 1024));
    }

    private static String sha256(Path path) throws Exception {
        byte[] digest = MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(path));
        StringBuilder hash = new StringBuilder(64);
        for (byte b : digest) hash.append(String.format("%02x", b & 255));
        return hash.toString();
    }

    private void run(Instrumentation instrumentation) {
        try {
            event("started", "");
            verifySaves();
            phase = "client";
            await(240, () -> findClient(instrumentation));
            phase = "title";
            await(210, () -> schedule(client, this::title));
            schedule(client, () -> { checkMods(); return null; });
            event("title", declinedUpdate ? ",\"action\":\"escape_minimap_update\"" : "");
            phase = reopen.isEmpty() ? "create" : "reopen";
            schedule(client, () -> { openWorld(); return null; });
            await(180, () -> schedule(client, () -> player() != null && server() != null));
            Object server = schedule(client, this::server);
            schedule(server, () -> { checkWorld(server); return null; });
            String details = ",\"authorDefaultWorldType\":true,\"mode\":\"SURVIVAL\",\"commands\":false,\"published\":false";
            if (reopen.isEmpty()) {
                event("world_created", details);
            } else {
                event("world_reopened", details + ",\"verifiedInputLevelDatSha256\":\"" + reopen + "\"");
            }
            phase = "save";
            Thread.sleep(2500);
            verifySaves();
            require(schedule(client, () -> player() != null && server() == server), "lost local world");
            schedule(server, () -> {
                checkWorld(server);
                call(call(server, "func_184103_al"), "func_72389_g");
                require(Boolean.TRUE.equals(invoke(server.getClass(), server, "func_213211_a",
                        new Class<?>[] {boolean.class, boolean.class, boolean.class}, false, true, false)),
                        "save failed");
                return null;
            });
            event("world_saved", ",\"levelDatSha256\":\"" + levelHash() + "\",\"levelDatBytes\":"
                    + Files.size(world.resolve("level.dat")));
            event("complete", ",\"worldSaved\":true,\"worldReopened\":" + !reopen.isEmpty());
        } catch (Throwable error) {
            while (error.getCause() != null && error.getCause() != error) error = error.getCause();
            String reason = error instanceof IllegalStateException || error instanceof ReflectiveOperationException
                    ? String.valueOf(error.getMessage()).replaceAll("[^A-Za-z0-9 ._:-]", "?") : "";
            try {
                event("failure", ",\"phase\":\"" + phase + "\",\"type\":\"" + error.getClass().getSimpleName()
                        + "\",\"message\":\"" + reason + "\"");
            } catch (Exception failed) {
                System.err.println("[Forge165WorldQa] Could not record failure.");
            }
        } finally {
            try { report.close(); } catch (Exception ignored) { }
            if (ownsClient) ((Executor) client).execute(() -> {
                try { call(client, "func_71400_g"); }
                catch (Exception failed) { System.err.println("[Forge165WorldQa] Could not request shutdown."); }
            });
        }
    }

    private boolean findClient(Instrumentation instrumentation) throws Exception {
        boolean running = Thread.getAllStackTraces().values().stream().flatMap(Arrays::stream)
                .anyMatch(frame -> MC.equals(frame.getClassName()) && "func_99999_d".equals(frame.getMethodName()));
        if (!running) return false;
        for (Class<?> type : instrumentation.getAllLoadedClasses()) {
            if (!MC.equals(type.getName())) continue;
            client = invoke(type, null, "func_71410_x", NONE);
            if (client != null) {
                loader = type.getClassLoader();
                return true;
            }
        }
        return false;
    }

    private boolean title() throws Exception {
        require(((File) field(client, "field_71412_D")).toPath().toRealPath().equals(game), "wrong active client");
        ownsClient = true;
        Object current = screen();
        if (current == null || call(client, "func_213250_au") != null || player() != null || server() != null) {
            return false;
        }
        if ("title".equals(phase) && !declinedUpdate && UPDATE_SCREEN.equals(current.getClass().getName())) {
            declineMinimapUpdate(current);
            return false;
        }
        return type(GUI + "MainMenuScreen").isInstance(current);
    }

    /** Only the pinned All in One prompt, on the client thread. Escape calls ConfirmScreen.accept(false). */
    private void declineMinimapUpdate(Object current) throws Exception {
        verifySaves();
        require("23.6.0".equals(checkMods().get("xaerominimap")), "unexpected minimap version");
        Path jar = file(directory(game, "mods").resolve("Xaeros_Minimap_23.6.0_Forge_1.16.5.jar"), 16 << 20);
        require(jar.toRealPath().equals(jar) && MINIMAP_SHA256.equals(sha256(jar)), "unexpected minimap artifact");
        Class<?> confirm = type(GUI + "ConfirmScreen");
        Class<?> parent = current.getClass().getSuperclass();
        require(current.getClass() == type(UPDATE_SCREEN) && parent == type("xaero.common.patreon.GuiUpdateAll")
                && parent.getSuperclass() == confirm, "unexpected update screen");
        Method escape = current.getClass().getMethod("func_231046_a_", int.class, int.class, int.class);
        require(escape.getDeclaringClass() == confirm && current == screen() && call(client, "func_213250_au") == null
                && player() == null && server() == null, "unexpected update context");
        declinedUpdate = true;
        require(Boolean.TRUE.equals(escape.invoke(current, 256, 1, 0)), "minimap prompt ignored Escape");
    }

    private Map<String, String> checkMods() throws Exception {
        Object list = invoke(type("net.minecraftforge.fml.ModList"), null, "get", NONE);
        Map<String, String> mods = new HashMap<>();
        for (Object entry : (Iterable<?>) call(list, "getMods")) {
            mods.put(String.valueOf(call(entry, "getModId")), String.valueOf(call(entry, "getVersion")));
        }
        require("1.16.5".equals(mods.get("minecraft")) && "36.2.34".equals(mods.get("forge"))
                && mods.containsKey("oneblock") && mods.containsKey("skyblockbuilder")
                && !mods.containsKey("e4steam"), "unexpected mod list");
        return mods;
    }

    private void openWorld() throws Exception {
        require(title(), "expected main menu");
        verifySaves();
        if (!reopen.isEmpty()) {
            require(reopen.equals(levelHash()), "post-exit level hash mismatch");
            invoke(client.getClass(), client, "func_238191_a_", new Class<?>[] {String.class}, name);
            return;
        }
        require(Files.notExists(world, LinkOption.NOFOLLOW_LINKS), "world already exists");
        Class<?>[] screenType = {type(GUI + "Screen")};
        Object creation = invoke(type(GUI + "CreateWorldScreen"), null, "func_243425_a", screenType, screen());
        invoke(client.getClass(), client, "func_147108_a", screenType, creation);
        Object box = field(creation, "field_146333_g");
        invoke(box.getClass(), box, "func_146180_a", new Class<?>[] {String.class}, name);
        require(Boolean.FALSE.equals(field(creation, "field_146340_t"))
                && "SURVIVAL".equals(((Enum<?>) field(creation, "field_228197_f_")).name()),
                "wrong creation defaults");
        call(field(creation, "field_195355_B"), "func_230930_b_");
    }

    private void checkWorld(Object server) throws Exception {
        require(Boolean.FALSE.equals(call(server, "func_71344_c")), "expected private world");
        Object data = call(server, "func_240793_aU_");
        require(name.equals(call(data, "func_76065_j")), "wrong level name");
        require(Boolean.FALSE.equals(call(data, "func_76086_u"))
                && "SURVIVAL".equals(((Enum<?>) call(data, "func_76077_q")).name()), "wrong world settings");
        Object generator = call(call(data, "func_230418_z_"), "func_236225_f_");
        require(SKYBLOCK.equals(generator.getClass().getName()), "wrong overworld generator");
    }

    private Object player() throws Exception { return field(client, "field_71439_g"); }
    private Object screen() throws Exception { return field(client, "field_71462_r"); }
    private Object server() throws Exception { return call(client, "func_71401_C"); }
    private Class<?> type(String name) throws Exception { return Class.forName(name, false, loader); }

    private static <T> T schedule(Object owner, Callable<T> task) throws Exception {
        CompletableFuture<T> result = new CompletableFuture<>();
        ((Executor) owner).execute(() -> {
            try { result.complete(task.call()); }
            catch (Throwable error) { result.completeExceptionally(error); }
        });
        return result.get(150, TimeUnit.SECONDS);
    }

    private static void await(int seconds, Callable<Boolean> condition) throws Exception {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(seconds);
        do {
            if (condition.call()) return;
            Thread.sleep(250);
        } while (System.nanoTime() < deadline);
        throw new IllegalStateException("timeout");
    }

    private static Object field(Object instance, String name) throws Exception {
        for (Class<?> c = instance.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field field = c.getDeclaredField(name);
                field.setAccessible(true);
                return field.get(instance);
            } catch (NoSuchFieldException missing) { }
        }
        throw new NoSuchFieldException(name);
    }

    private static Object call(Object target, String name) throws Exception {
        return invoke(target.getClass(), target, name, NONE);
    }

    private static Object invoke(Class<?> type, Object target, String name, Class<?>[] types, Object... args)
            throws Exception {
        Method method = type.getMethod(name, types);
        method.setAccessible(true);
        return method.invoke(target, args);
    }

    private void event(String kind, String fields) throws Exception {
        String record = "{\"kind\":\"" + kind + "\",\"world\":\"" + name
                + "\",\"minecraft\":\"1.16.5\",\"utc\":\"" + Instant.now() + "\"" + fields + "}\n";
        report.write(record.getBytes(StandardCharsets.UTF_8));
        report.flush();
    }

    private static void require(boolean condition, String message) {
        if (!condition) throw new IllegalStateException(message);
    }
}
