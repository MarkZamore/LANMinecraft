package lanminecraft.qa;

import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.HexFormat;

/** Constructor and report contract only. This process has no Minecraft classes. */
public final class GuardTest {
    private static final String KEY = "lanminecraft.worldqa.";

    private static void reject() throws Exception {
        try {
            new Forge118WorldQa();
            throw new AssertionError("Accepted an invalid fixture");
        } catch (IllegalStateException expected) {
            // Expected refusal.
        }
    }

    public static void main(String[] args) throws Exception {
        Path run = Path.of(args[0]).toRealPath();
        Path test = run.getParent().getParent().getParent();
        if (!run.endsWith("artifacts/agent-runs/test")
                || !test.getFileName().toString().matches("guard-[0-9a-f]{32}")
                || !test.getParent().endsWith("runtime/qa-agents/forge118")) {
            throw new SecurityException("Synthetic fixture required");
        }
        Path runtime = run.resolve("runtime");
        String version = args[1];
        String name = version.equals("1.18.2") ? "FTB Inferno" : "UniversIO";
        String world = version.equals("1.18.2") ? "LanMcWorldQa118" : "LanMcWorldQa119";
        System.setProperty(KEY + "run", run.toString());
        System.setProperty(KEY + "game", runtime.resolve("Игра QA/Minecraft/Personal/Instances").resolve(name).toString());
        System.setProperty(KEY + "minecraftVersion", version);
        Path agent = runtime.resolve("qa-agents/forge118");
        Path first = agent.resolve(version + "-first");
        System.setProperty(KEY + "evidence", first.toString());
        System.setProperty(KEY + "worldSuffix", "../bogus");
        reject();
        System.clearProperty(KEY + "worldSuffix");
        Forge118WorldQa probe = new Forge118WorldQa();
        probe.event("started", "");
        probe.event("title", "");
        var lines = Files.readAllLines(first.resolve("world-qa.jsonl"));
        if (lines.size() != 2 || !lines.get(1).contains("\"kind\":\"title\"")) {
            throw new AssertionError("Missing event");
        }
        reject(); // no overwriting an earlier report
        Files.delete(first.resolve("world-qa.jsonl"));
        Path diagnostics = first.resolve("world-qa-screens.jsonl");
        Files.createFile(diagnostics);
        try { reject(); }
        finally { Files.delete(diagnostics); }
        Path data = runtime.resolve("Игра QA/Minecraft/Worlds").resolve(name).resolve(world).resolve("level.dat");
        Files.createDirectory(data.getParent());
        Files.writeString(data, "Synthetic bytes, not a game world", java.nio.file.StandardOpenOption.CREATE_NEW);
        reject(); // fresh creation under an occupied name
        System.setProperty(KEY + "evidence", agent.resolve(version + "-reopen").toString());
        System.setProperty(KEY + "reopenLevelSha256", "0".repeat(64));
        reject();
        String digest = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(Files.readAllBytes(data)));
        System.setProperty(KEY + "reopenLevelSha256", digest);
        new Forge118WorldQa();
        System.setProperty(KEY + "game", first.toString());
        reject();
        System.out.println("PASS " + version + " fresh, reopen and 6 negative controls");
    }
}
