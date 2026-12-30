import java.io.IOException;
import java.lang.instrument.Instrumentation;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.time.Instant;
import java.util.HexFormat;
import java.util.Map;

import static java.nio.file.LinkOption.NOFOLLOW_LINKS;
import static java.nio.file.StandardOpenOption.APPEND;
import static java.nio.file.StandardOpenOption.CREATE_NEW;

/** Contract adapter for the pack's own 1.6.4 native client-tick probe. QA only. */
public final class BtwLocalQa {
    private static final String KEY = "lanminecraft.worldqa.";
    private static final String PACK = "Better Than Wolves";
    private static final String WORLD = "LanMcWorldQa164";
    private static final String VERSION = "1.6.4";
    private static final Map<String, String> MODS = Map.of(
        "Nightmare-Mode-1.1.6.jar", "be8528a5e834faac4d999cfac9038a85f144500521ba9f8e4c19c035b941d248",
        "btw-lan-bridge-1.0.0.jar", "59e90f91412f3ade2afed296f75d25734585ba1d3532c58ae5fb30e3e3268162",
        "btwce-3.1.1.jar", "ef2b16a0183d810f3c9c526758fc56a2ef3ef540346d2e1cc442f7f9f892739d");
    private static Cycle cycle;

    static void check(boolean ok, String problem) throws IOException {
        if (!ok) throw new IOException(problem);
    }

    static Path plain(Path dir) throws IOException {
        check(dir.isAbsolute() && dir.equals(dir.normalize()) && Files.isDirectory(dir, NOFOLLOW_LINKS)
            && dir.equals(dir.toRealPath()), "Unexpected fixture directory");
        return dir;
    }

    private static String hash(Path path, int limit) throws IOException {
        check(Files.isRegularFile(path, NOFOLLOW_LINKS) && path.equals(path.toRealPath())
            && Files.size(path) > 0 && Files.size(path) <= limit, "Missing or unexpected file");
        try (var input = Files.newInputStream(path, NOFOLLOW_LINKS)) {
            var digest = MessageDigest.getInstance("SHA-256");
            byte[] data = new byte[32768];
            for (int n; (n = input.read(data)) >= 0;) digest.update(data, 0, n);
            return HexFormat.of().formatHex(digest.digest());
        } catch (NoSuchAlgorithmException impossible) {
            throw new AssertionError(impossible);
        }
    }

    private static void verifyMods(Path mods) throws IOException {
        int count = 0;
        try (var files = Files.newDirectoryStream(plain(mods), "*.jar")) {
            for (var file : files) {
                String pin = MODS.get(file.getFileName().toString());
                check(pin != null && pin.equals(hash(file, 64 << 20)), "Unexpected fixture mod");
                count++;
            }
        }
        check(count == MODS.size(), "Missing pack components");
    }

    public static void premain(String ignored, Instrumentation instrumentation) throws Exception {
        check(VERSION.equals(System.getProperty(KEY + "minecraftVersion"))
            && System.getProperty(KEY + "worldSuffix", "").isEmpty(), "Unexpected version or suffix");
        check("true".equals(System.getProperty("btw.qa.hiddenWindow")), "Hidden AWT parent required");
        for (String property : System.getProperties().stringPropertyNames()) {
            check(!property.startsWith("btw.qa.") || property.equals("btw.qa.hiddenWindow"),
                "Unsupported optional probe");
        }
        Path run = plain(Path.of(System.getProperty(KEY + "run")));
        check(run.endsWith("artifacts/agent-runs/rust-migration")
            && Files.isRegularFile(run.resolve("RUN.json"), NOFOLLOW_LINKS), "Unknown run");
        Path runtime = plain(run.resolve("runtime"));
        Path install = plain(runtime.resolve("Игра QA"));
        Path marker = install.resolve(".runtime-qa");
        check(Files.isRegularFile(marker, NOFOLLOW_LINKS) && Files.size(marker) == 13
            && Files.readString(marker).equals("lm-runtime-qa"), "Unknown fixture");
        Path minecraft = plain(install.resolve("Minecraft"));
        Path game = plain(Path.of(System.getProperty(KEY + "game")));
        check(game.equals(minecraft.resolve("Personal/Instances").resolve(PACK)), "Unexpected game");
        String pin = System.getProperty(KEY + "reopenLevelSha256", "");
        Path evidence = plain(Path.of(System.getProperty(KEY + "evidence")));
        check(evidence.equals(runtime.resolve("qa-agents/btw").resolve(VERSION
            + (pin.isEmpty() ? "-first" : "-reopen"))), "Unexpected evidence directory");
        check(Files.notExists(evidence.resolve("events.tsv"), NOFOLLOW_LINKS)
            && Files.notExists(evidence.resolve("stop.flag"), NOFOLLOW_LINKS), "Stale probe output");
        Path saves = plain(minecraft.resolve("Worlds").resolve(PACK));
        cycle = new Cycle(game.resolve("saves"), saves, evidence, pin);
        try {
            cycle.input();
            verifyMods(game.resolve("mods"));
            System.setProperty("btw.qa.root", runtime.toString());
            System.setProperty("btw.qa.game", game.toString());
            System.setProperty("btw.qa.evidence", evidence.toString());
            System.setProperty("btw.qa.world", WORLD);
            System.setProperty("btw.qa.mode", pin.isEmpty() ? "fresh" : "reenter");
            BtwQaAgent.premain("", instrumentation);
        } catch (Exception problem) {
            cycle.fail();
            throw problem;
        }
    }

    static synchronized void signal(String name, String detail) throws IOException {
        if (name.equals("agent_failure")) {
            cycle.fail();
        } else {
            cycle.accept(name, detail);
        }
    }

    static final class Cycle {
        private final Path link, saves, world, receipt;
        private final String pin;
        private int stage;
        private boolean hidden, failed;

        Cycle(Path link, Path saves, Path evidence, String pin) throws IOException {
            this.link = link;
            this.saves = saves;
            this.world = saves.resolve(WORLD);
            this.pin = pin;
            this.receipt = plain(evidence).resolve("world-qa.jsonl");
            check(Files.notExists(receipt, NOFOLLOW_LINKS), "Stale QA result");
        }

        private Path level() throws IOException {
            check(Files.isSameFile(link, plain(saves)), "Changed saves junction");
            return plain(world).resolve("level.dat");
        }

        void input() throws IOException {
            check(Files.isSameFile(link, plain(saves)), "Unexpected saves junction");
            if (pin.isEmpty()) check(Files.notExists(world, NOFOLLOW_LINKS), "World already exists");
            else check(pin.matches("[0-9a-f]{64}") && pin.equals(hash(level(), 16 << 20)),
                "Unexpected closed save");
        }

        private void write(String kind, String extra) throws IOException {
            String line = "{\"kind\":\"" + kind + "\",\"world\":\"" + WORLD
                + "\",\"minecraft\":\"" + VERSION + "\",\"utc\":\"" + Instant.now() + "\"" + extra + "}\n";
            Files.writeString(receipt, line, stage == 0 ? CREATE_NEW : APPEND, NOFOLLOW_LINKS);
        }

        void fail() throws IOException {
            if (failed) return;
            failed = true;
            write("failure", ",\"stage\":" + stage);
            // The original probe retries the real pause-menu quit gate on a failed tick.
            Files.writeString(receipt.resolveSibling("stop.flag"), "", CREATE_NEW, NOFOLLOW_LINKS);
        }

        void accept(String name, String detail) throws IOException {
            if (failed) return;
            switch (name) {
                case "agent_ready" -> {
                    check(stage == 0, "Unexpected startup");
                    write("started", "");
                    stage = 1;
                }
                case "native_hidden_display" -> {
                    check(stage == 1 && detail.equals("unshownNonFocusableParent=true"), "Display verification");
                    hidden = true;
                }
                case "native_title_menu" -> {
                    check(stage == 1 && hidden, "Hidden display missing");
                    input();
                    write("title", ",\"hiddenWindow\":true");
                    stage = 2;
                }
                case "native_create_requested", "native_reenter_requested" -> {
                    check(stage == 2 && pin.isEmpty() == name.equals("native_create_requested"),
                        "Wrong native world action");
                    stage = 3;
                }
                case "native_world_joined" -> {
                    check(stage == 3, "Unexpected join");
                    if (pin.isEmpty()) write("world_created", "");
                    else write("world_reopened", ",\"verifiedInputLevelDatSha256\":\"" + pin + "\"");
                    stage = 4;
                }
                case "native_save_quit_requested" -> {
                    check(stage == 4 && detail.startsWith("authorPauseMenuGateRespected=true;worldTicks=")
                        && Integer.parseInt(detail.substring(detail.lastIndexOf('=') + 1)) >= 200,
                        "No verified pause-menu exit");
                    stage = 5;
                }
                case "native_saved_returned_to_menu" -> {
                    check(stage == 5, "Missing native save request");
                    Path file = level();
                    String after = hash(file, 16 << 20);
                    check(!after.equals(pin), "Unchanged level.dat");
                    write("world_saved", ",\"levelDatSha256\":\"" + after
                        + "\",\"levelDatBytes\":" + Files.size(file));
                    stage = 6;
                }
                case "native_shutdown_requested" -> {
                    check(stage == 6 && detail.equals("normalGameShutdown=true"), "No normal shutdown");
                    write("complete", "");
                    stage = 7;
                }
                default -> { /* Native progress and renderer diagnostics stay in the private TSV. */ }
            }
        }
    }
}
