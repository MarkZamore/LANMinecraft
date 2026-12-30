package lanminecraft.qa;

import java.io.File;
import java.io.IOException;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.time.Instant;
import java.util.Arrays;
import java.util.HexFormat;
import java.util.concurrent.Callable;
import java.util.concurrent.Executor;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

import static java.nio.file.LinkOption.NOFOLLOW_LINKS;
import static java.nio.file.StandardOpenOption.APPEND;
import static java.nio.file.StandardOpenOption.CREATE_NEW;

/**
 * Disposable Forge 40.2.34 / 43.2.10 lifecycle fixture. Uses the SRG
 * calls exercised in PackData/CurseForge/Forge118SteamQaAgent.java.
 * No transformers, OS input, network actions or modifications to JARs.
 */
public final class Forge118WorldQa {
    private static final String KEY = "lanminecraft.worldqa.";
    private static final String MC = "net.minecraft.client.Minecraft";
    private static final String SCREENS = "net.minecraft.client.gui.screens.";
    private static final String LEVEL = "net.minecraft.world.level.";
    private final long deadline = System.nanoTime() + TimeUnit.MINUTES.toNanos(11);
    private final Path game, saves, world, receipt, diagnostics;
    private final String version, name, pin;
    private final boolean legacy;
    private Object client;
    private ClassLoader loader;
    private boolean verifiedClient;
    private boolean declinedUpdate;
    private String phase = "init";
    private long phaseDeadline = deadline;
    private volatile String lastScreen = "unknown", lastOverlay = "unknown";
    private String lastPhase = "";
    private int observations;

    static void require(boolean ok, String message) {
        if (!ok) throw new IllegalStateException(message);
    }

    private static Path directory(String property) throws IOException {
        Path path = Path.of(System.getProperty(KEY + property)).normalize();
        require(path.isAbsolute() && path.toRealPath().equals(path)
                && Files.isDirectory(path, NOFOLLOW_LINKS), "Expected a private directory");
        return path;
    }

    Forge118WorldQa() throws Exception {
        Path run = directory("run");
        require(run.getParent().endsWith("artifacts/agent-runs")
                && Files.isRegularFile(run.resolve("RUN.json"), NOFOLLOW_LINKS), "Unmarked run");
        Path runtime = run.resolve("runtime");
        Path install = runtime.resolve("Игра QA");
        Path marker = install.resolve(".runtime-qa");
        require(install.toRealPath().equals(install) && Files.isRegularFile(marker, NOFOLLOW_LINKS)
                && Files.size(marker) == 13 && Files.readString(marker).equals("lm-runtime-qa"), "Unknown instance");
        game = directory("game");
        Path mc = install.resolve("Minecraft");
        require(game.getParent().equals(mc.resolve("Personal/Instances")), "Not a fixture game");
        Path evidence = directory("evidence");
        require(evidence.getParent().equals(runtime.resolve("qa-agents/forge118")), "Not a fixture report");
        receipt = evidence.resolve("world-qa.jsonl");
        diagnostics = evidence.resolve("world-qa-screens.jsonl");
        require(Files.notExists(receipt, NOFOLLOW_LINKS) && Files.notExists(diagnostics, NOFOLLOW_LINKS), "Existing report");
        version = System.getProperty(KEY + "minecraftVersion", "");
        legacy = version.equals("1.18.2");
        require(legacy || version.equals("1.19.2"), "Unsupported version");
        require(game.endsWith(legacy ? "FTB Inferno" : "UniversIO"), "Different QA pack");
        String suffix = System.getProperty(KEY + "worldSuffix", "");
        require(suffix.matches("[A-Za-z0-9_-]{0,16}"), "Invalid world suffix");
        name = (legacy ? "LanMcWorldQa118" : "LanMcWorldQa119") + suffix;
        pin = System.getProperty(KEY + "reopenLevelSha256", "");
        require(evidence.endsWith(version + (pin.isEmpty() ? "-first" : "-reopen")), "Wrong QA report mode");
        saves = mc.resolve("Worlds").resolve(game.getFileName());
        world = saves.resolve(name);
        verifyInput();
    }

    private void verifyInput() throws Exception {
        require(saves.toRealPath().equals(saves) && Files.isSameFile(game.resolve("saves"), saves),
                "Changed saves target");
        if (pin.isEmpty()) {
            require(Files.notExists(world, NOFOLLOW_LINKS), "QA world already exists");
        } else {
            require(pin.matches("[0-9a-f]{64}") && pin.equals(levelHash()), "Different level.dat");
        }
    }

    private String levelHash() throws Exception {
        Path data = world.resolve("level.dat");
        require(world.toRealPath().equals(world) && Files.isRegularFile(data, NOFOLLOW_LINKS)
                && Files.size(data) > 0 && Files.size(data) <= (16 << 20), "Expected an ordinary saved world");
        return HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(data)));
    }

    public static void premain(String ignored, Instrumentation instrumentation) {
        try {
            var probe = new Forge118WorldQa();
            probe.event("started", "");
            Thread worker = new Thread(() -> probe.run(instrumentation), "Forge-local-world-QA");
            worker.setDaemon(true);
            worker.start();
        } catch (Exception failure) {
            // Fail closed rather than letting an unintended client start.
            throw new IllegalStateException("Invalid local QA fixture", failure);
        }
    }

    private void run(Instrumentation instrumentation) {
        try {
            phase = "client";
            until(() -> {
                // Resolve MC members only after the native game has entered its run loop.
                if (Thread.getAllStackTraces().values().stream().flatMap(Arrays::stream)
                        .noneMatch(f -> MC.equals(f.getClassName()) && "m_91374_".equals(f.getMethodName()))) return false;
                for (Class<?> type : instrumentation.getAllLoadedClasses()) {
                    if (!MC.equals(type.getName())) continue;
                    client = invokeMethod(type, null, "m_91087_", new Class<?>[0]);
                    if (client == null) continue;
                    loader = type.getClassLoader();
                    return true;
                }
                return false;
            });
            phase = "title";
            phaseDeadline = Math.min(deadline, System.nanoTime() + TimeUnit.SECONDS.toNanos(120));
            until(() -> onClient(() -> {
                require(((File) field("f_91069_")).toPath().toRealPath().equals(game), "Wrong game");
                verifiedClient = true;
                Object screen = observe();
                if (screen == null || !lastOverlay.equals("null")) return false;
                if (!legacy && !declinedUpdate && lastScreen.equals("xaero.common.gui.GuiWidgetUpdateAll")) {
                    declineMinimapUpdate(screen);
                    return false;
                }
                if (screen.getClass().getName().equals(SCREENS + "AccessibilityOnboardingScreen")) {
                    call(screen, "m_7379_");
                    return false;
                }
                return type(SCREENS + "TitleScreen").isInstance(screen)
                        && field("f_91074_") == null && call(client, "m_91092_") == null;
            }));
            phaseDeadline = deadline;
            event("title", "");
            phase = "open";
            onClient(() -> { observe(); open(); return null; });
            phase = "join";
            until(() -> onClient(() -> {
                observe();
                return field("f_91074_") != null && call(client, "m_91092_") != null;
            }));
            Object server = onClient(() -> call(client, "m_91092_"));
            Thread.sleep(2500);
            require(onClient(() -> field("f_91074_") != null && call(client, "m_91092_") == server),
                    "World did not remain open");
            require(Boolean.FALSE.equals(schedule((Executor) server, () -> call(server, "m_6992_"))),
                    "Server not private");
            if (pin.isEmpty()) event("world_created", "");
            else event("world_reopened", ",\"verifiedInputLevelDatSha256\":\"" + pin + "\"");
            phase = "save";
            onClient(this::observe);
            require(Boolean.TRUE.equals(schedule((Executor) server, () -> invoke(server, "m_195514_",
                    new Class<?>[]{boolean.class, boolean.class, boolean.class}, false, true, false))),
                    "Native saveEverything failed");
            event("world_saved", ",\"levelDatSha256\":\"" + levelHash()
                    + "\",\"levelDatBytes\":" + Files.size(world.resolve("level.dat")));
            phase = "stop";
            onClient(() -> {
                observe();
                call(client, "m_91395_");
                event("complete", ",\"stopRequested\":true");
                return null;
            });
        } catch (Throwable failure) {
            Throwable cause = failure;
            while (cause.getCause() != null && cause.getCause() != cause) cause = cause.getCause();
            try {
                event("failure", ",\"phase\":\"" + phase + "\",\"screen\":\"" + lastScreen
                        + "\",\"overlay\":\"" + lastOverlay + "\",\"exception\":\""
                        + cause.getClass().getSimpleName().replaceAll("[^a-zA-Z0-9_]", "") + "\"");
            } catch (IOException ignored) { }
            if (verifiedClient) ((Executor) client).execute(() -> {
                try { call(client, "m_91395_"); }
                catch (ReflectiveOperationException ignored) { }
            });
        }
    }

    private static String className(Object value) {
        if (value == null) return "null";
        String name = value.getClass().getName();
        return name.length() <= 256 && name.matches("[A-Za-z0-9_.$]+") ? name : "other";
    }

    /** One in-game Escape on the observed UniversIO fixture. No OS input or direct updater calls. */
    private void declineMinimapUpdate(Object screen) throws Exception {
        Path jar = game.resolve("mods/Xaeros_Minimap_23.5.0_Forge_1.19.1.jar");
        require(Files.isRegularFile(jar, NOFOLLOW_LINKS) && jar.toRealPath().equals(jar)
                && Files.size(jar) <= (16 << 20)
                && HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(jar)))
                    .equals("ab7cfc2d490368c67f09326e579e415bf49c41e1149d24197e6ef6d41c24ab92"),
                "Unexpected minimap artifact");
        require(screen.getClass().getSuperclass().getName().equals("xaero.common.patreon.GuiUpdateAll")
                && type(SCREENS + "ConfirmScreen").isInstance(screen) && screen == field("f_91080_")
                && field("f_91074_") == null && call(client, "m_91092_") == null, "Unexpected update context");
        declinedUpdate = true;
        Object handled = invoke(screen, "m_7933_", new Class<?>[]{int.class, int.class, int.class}, 256, 1, 0);
        Files.writeString(diagnostics, "{\"utc\":\"" + Instant.now()
                + "\",\"phase\":\"title\",\"screen\":\"" + lastScreen
                + "\",\"action\":\"escape_minimap_update\",\"handled\":" + Boolean.TRUE.equals(handled) + "}\n",
                APPEND, NOFOLLOW_LINKS);
        observe();
    }

    /** Sample class names only on the game thread. No screen contents are recorded. */
    private Object observe() throws Exception {
        Object screen = field("f_91080_");
        String active = className(screen), overlay = className(call(client, "m_91265_"));
        if (!phase.equals(lastPhase) || !active.equals(lastScreen) || !overlay.equals(lastOverlay)) {
            lastPhase = phase;
            lastScreen = active;
            lastOverlay = overlay;
            if (observations < 128) {
                String line = "{\"utc\":\"" + Instant.now() + "\",\"phase\":\"" + phase
                        + "\",\"screen\":\"" + active + "\",\"overlay\":\"" + overlay + "\"}\n";
                if (observations++ == 0) Files.writeString(diagnostics, line, CREATE_NEW);
                else Files.writeString(diagnostics, line, APPEND, NOFOLLOW_LINKS);
            }
        }
        return screen;
    }

    private void open() throws Exception {
        verifyInput();
        require(type(SCREENS + "TitleScreen").isInstance(field("f_91080_")), "Not at title");
        Object flow = legacy ? client : call(client, "m_231466_");
        if (!pin.isEmpty()) {
            if (legacy) invoke(client, "m_91200_", new Class<?>[]{String.class}, name);
            else invoke(flow, "m_233133_", new Class<?>[]{type(SCREENS + "Screen"), String.class}, field("f_91080_"), name);
            return;
        }
        Class<?> settings = type(LEVEL + "LevelSettings");
        Class<?> mode = type(LEVEL + "GameType");
        Class<?> difficulty = type("net.minecraft.world.Difficulty");
        Class<?> rules = type(LEVEL + "GameRules");
        Class<?> packs = type(LEVEL + "DataPackConfig");
        Object level = settings.getConstructor(String.class, mode, boolean.class, difficulty, boolean.class, rules, packs)
                .newInstance(name, mode.getField("SURVIVAL").get(null), false, difficulty.getField("NORMAL").get(null),
                        false, rules.getConstructor().newInstance(), packs.getField("f_45842_").get(null));
        Class<?> registry = type("net.minecraft.core.RegistryAccess");
        Class<?> generation = type(LEVEL + "levelgen.WorldGenSettings");
        Object access = invokeMethod(registry, null, "m_206197_", new Class<?>[0]);
        Class<?> factory = legacy ? generation : type(LEVEL + "levelgen.presets.WorldPresets");
        Object generator = invokeMethod(factory, null, legacy ? "m_190050_" : "m_226449_", new Class<?>[]{registry}, access);
        invoke(flow, legacy ? "m_205185_" : "m_233157_",
                new Class<?>[]{String.class, settings, registry, generation}, name, level, access, generator);
    }

    private void until(Callable<Boolean> ready) throws Exception {
        while (System.nanoTime() < phaseDeadline) {
            if (ready.call()) return;
            Thread.sleep(250);
        }
        throw new TimeoutException();
    }

    private <T> T schedule(Executor executor, Callable<T> body) throws Exception {
        FutureTask<T> task = new FutureTask<>(body);
        executor.execute(task);
        try { return task.get(phaseDeadline - System.nanoTime(), TimeUnit.NANOSECONDS); }
        finally { task.cancel(false); }
    }

    private <T> T onClient(Callable<T> action) throws Exception { return schedule((Executor) client, action); }

    private Class<?> type(String name) throws ClassNotFoundException { return Class.forName(name, false, loader); }

    private Object field(String name) throws ReflectiveOperationException {
        Field f = type(MC).getDeclaredField(name);
        f.setAccessible(true);
        return f.get(client);
    }

    private static Object call(Object target, String name) throws ReflectiveOperationException {
        return invoke(target, name, new Class<?>[0]);
    }

    private static Object invoke(Object target, String name, Class<?>[] signature, Object... arguments)
            throws ReflectiveOperationException {
        return invokeMethod(target.getClass(), target, name, signature, arguments);
    }

    private static Object invokeMethod(Class<?> owner, Object target, String name, Class<?>[] signature, Object... arguments)
            throws ReflectiveOperationException {
        for (Class<?> t = owner; t != null; t = t.getSuperclass()) {
            try {
                Method method = t.getDeclaredMethod(name, signature);
                method.setAccessible(true);
                return method.invoke(target, arguments);
            } catch (NoSuchMethodException ignored) { }
        }
        throw new NoSuchMethodException(name);
    }

    void event(String kind, String details) throws IOException {
        String line = "{\"kind\":\"" + kind + "\",\"utc\":\"" + Instant.now()
                + "\",\"minecraft\":\"" + version + "\",\"world\":\"" + name + "\"" + details + "}\n";
        if (kind.equals("started")) Files.writeString(receipt, line, CREATE_NEW);
        else Files.writeString(receipt, line, APPEND, NOFOLLOW_LINKS);
    }
}
