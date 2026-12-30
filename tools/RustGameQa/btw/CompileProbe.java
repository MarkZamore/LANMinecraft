import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import javax.tools.JavaFileObject;
import javax.tools.SimpleJavaFileObject;
import javax.tools.ToolProvider;

/** Adapt only the QA contract in memory. Never emit or edit a pack source file. */
final class CompileProbe {
    private static String substitute(String text, String match, int expected, String replacement) {
        if ((text.length() - text.replace(match, "").length()) / match.length() != expected)
            throw new IllegalArgumentException("Pack probe contract changed");
        return text.replace(match, replacement);
    }

    public static void main(String[] args) throws Exception {
        String source = Files.readString(Path.of(args[0]));
        source = substitute(source, "fixture.resolve(\".btw-runtime-qa.json\")", 1,
            "fixture.resolve(\"Игра QA/.runtime-qa\")");
        source = substitute(source, "world.matches(\"BtwQa[A-Za-z0-9_-]{0,40}\")", 1,
            "world.equals(\"LanMcWorldQa164\")");
        // No live skin service is set up in this fixture. Preserve the game's
        // own JVM properties and only omit these optional QA observations.
        source = substitute(source, "!System.getProperty(\"minecraft.portable.skin.registry\",\"\").isBlank()",
            2, "false");
        String event = "private static synchronized void event(String name,String detail)throws IOException {";
        String adapted = substitute(source, event, 1, event + "\n        BtwLocalQa.signal(name, detail);");
        var compiler = ToolProvider.getSystemJavaCompiler();
        try (var files = compiler.getStandardFileManager(null, null, StandardCharsets.UTF_8)) {
            var pack = new SimpleJavaFileObject(URI.create("mem:///BtwQaAgent.java"), JavaFileObject.Kind.SOURCE) {
                @Override public CharSequence getCharContent(boolean ignored) { return adapted; }
            };
            var adapter = files.getJavaFileObjects(Path.of(args[1])).iterator().next();
            var options = List.of("--release", "17", "-proc:none", "-g:none", "-encoding", "UTF-8",
                "-classpath", args[2], "-d", args[3]);
            if (!compiler.getTask(null, files, null, options, null, List.of(pack, adapter)).call())
                throw new IllegalStateException("Compilation failed");
        }
    }
}
