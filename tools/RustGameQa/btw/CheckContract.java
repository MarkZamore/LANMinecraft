import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.HexFormat;

/** A synthetic state-machine check, with no client, server, GUI or network. */
final class CheckContract {
    private interface Check { void run() throws IOException; }

    private static void reject(Check check) throws IOException {
        try { check.run(); }
        catch (IOException expected) { return; }
        throw new AssertionError("Unexpected acceptance");
    }

    public static void main(String[] args) throws Exception {
        Path root = Path.of(args[0]).toRealPath();
        if (!root.getParent().endsWith("runtime/qa-agents/btw") || !root.getFileName().toString().startsWith("build-"))
            throw new IOException("Unexpected test directory");
        Path saves = Files.createDirectory(root.resolve("test-saves"));
        Path world = saves.resolve("LanMcWorldQa164");
        Path file = world.resolve("level.dat");
        reject(() -> new BtwLocalQa.Cycle(saves, saves, root, "0".repeat(64)).input());
        String pin = "";
        for (String mode : new String[]{"first", "reopen"}) {
            Path report = Files.createDirectory(root.resolve(mode));
            var cycle = new BtwLocalQa.Cycle(saves, saves, report, pin);
            cycle.input();
            cycle.accept("agent_ready", "");
            reject(() -> cycle.accept("native_title_menu", ""));
            cycle.accept("native_hidden_display", "unshownNonFocusableParent=true");
            cycle.accept("native_title_menu", "");
            reject(() -> cycle.accept("native_world_joined", ""));
            if (pin.isEmpty()) {
                cycle.accept("native_create_requested", "");
                Files.createDirectory(world);
            } else {
                cycle.accept("native_reenter_requested", "");
            }
            cycle.accept("native_world_joined", "");
            reject(() -> cycle.accept("native_shutdown_requested", "normalGameShutdown=true"));
            reject(() -> cycle.accept("native_save_quit_requested", "authorPauseMenuGateRespected=true;worldTicks=199"));
            cycle.accept("native_save_quit_requested", "authorPauseMenuGateRespected=true;worldTicks=200");
            reject(() -> cycle.accept("native_saved_returned_to_menu", ""));
            Files.writeString(file, "synthetic-" + mode);
            cycle.accept("native_saved_returned_to_menu", "");
            cycle.accept("native_shutdown_requested", "normalGameShutdown=true");
            var lines = Files.readAllLines(report.resolve("world-qa.jsonl"));
            var expected = new String[]{"started", "title", pin.isEmpty() ? "world_created" : "world_reopened",
                "world_saved", "complete"};
            if (lines.size() != 5) throw new AssertionError();
            for (int i = 0; i < expected.length; ++i)
                if (!lines.get(i).contains("\"kind\":\"" + expected[i] + "\"")) throw new AssertionError();
            if (!pin.isEmpty() && !lines.get(2).contains("\"verifiedInputLevelDatSha256\":\"" + pin + "\""))
                throw new AssertionError();
            pin = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(file)));
            if (!lines.get(3).contains("\"levelDatSha256\":\"" + pin + "\"")) throw new AssertionError();
        }
        var bad = new BtwLocalQa.Cycle(saves, saves, root, "0".repeat(64));
        reject(bad::input);
        reject(() -> new BtwLocalQa.Cycle(saves, saves, root, "").input());
        bad.fail();
        if (!Files.readString(root.resolve("world-qa.jsonl")).contains("\"kind\":\"failure\"")
            || !Files.isRegularFile(root.resolve("stop.flag"))) throw new AssertionError();
        System.out.println("PASS synthetic first/reopen, save ordering, hashes and failures. No game launched.");
    }
}
