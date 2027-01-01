package lanminecraft.pack.xaero;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.Arrays;
import java.util.regex.Pattern;

/** Only the native update prompt preference. No game classes or network hooks. */
public final class XaeroNotifications {
    public static void premain(String selection) {
        if (selection == null) return;
        for (String mode : selection.split(",")) {
            boolean legacy = mode.startsWith("legacy-");
            String type = legacy ? mode.substring(7) : mode;
            if (!type.equals("minimap") && !type.equals("world-map")) continue;
            Path config = Paths.get("config").toAbsolutePath().normalize();
            Path old = config.resolve(type.equals("minimap") ? "xaerominimap.txt" : "xaeroworldmap.txt");
            Path current = config.resolve("xaero").resolve(type).resolve("client.cfg");
            try {
                // Let Xaero import an existing old profile before creating a new client.cfg.
                boolean migrate = !legacy && Files.isRegularFile(old) && Files.notExists(current);
                if (legacy || migrate) set(config, old, "updateNotification", ":");
                else set(config, current, "update_notifications", " = ");
            } catch (IOException | SecurityException e) {
                System.err.println("Xaero notification setting unchanged for " + type + " (" + e.getClass().getSimpleName() + ")");
            }
        }
    }

    private static void set(Path root, Path path, String key, String delimiter) throws IOException {
        for (Path p = path; p.startsWith(root); p = p.getParent()) {
            if (Files.isSymbolicLink(p) || (Files.exists(p) && !p.toRealPath().equals(p))) return;
        }
        Files.createDirectories(path.getParent());
        byte[] preference = (key + delimiter + "false\n").getBytes(StandardCharsets.US_ASCII);
        if (Files.notExists(path)) {
            Files.write(path, preference, StandardOpenOption.CREATE_NEW);
            return;
        }
        if (!Files.isRegularFile(path) || Files.size(path) > 2 * 1024 * 1024) return;
        byte[] before = Files.readAllBytes(path);
        // A one-to-one byte mapping leaves unrelated text and its encoding untouched.
        String raw = new String(before, StandardCharsets.ISO_8859_1);
        String prefix = "(?im)^((?:\\xEF\\xBB\\xBF)?[ \\t]*" + key + "[ \\t]*" + delimiter.trim() + "[ \\t]*)";
        String changed = raw.replaceAll(prefix + "true(?=[ \\t]*(?:#.*)?$)", "$1false");
        if (raw.equals(changed)) {
            if (Pattern.compile(prefix).matcher(raw).find()) return;
            String newline = raw.contains("\r\n") ? "\r\n" : "\n";
            changed += (raw.isEmpty() || raw.endsWith("\n") ? "" : newline) + key + delimiter + "false" + newline;
        }
        Path temp = Files.createTempFile(path.getParent(), ".xaero-preference-", ".tmp");
        try {
            Files.write(temp, changed.getBytes(StandardCharsets.ISO_8859_1));
            if (Arrays.equals(before, Files.readAllBytes(path)))
                Files.move(temp, path, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
        } finally {
            Files.deleteIfExists(temp);
        }
    }
}
