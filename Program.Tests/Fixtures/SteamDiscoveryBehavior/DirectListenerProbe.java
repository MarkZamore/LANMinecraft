import java.net.InetAddress;
import java.util.jar.JarFile;
import minecraft.portable.identity.PortableDirectListenerTransformer;
import org.objectweb.asm.*;
import org.objectweb.asm.tree.*;

/** JVM verifier coverage for both publication signatures. The optional JAR mode only reads bytecode. */
public final class DirectListenerProbe {
    private static final String PREFIX = "minecraft.portable.identity.";
    private static final String CLASS = "net/minecraft/client/server/IntegratedServer";
    public static final class Listener {
        public InetAddress address;
        public int port;
        public void bind(InetAddress address, int port) { this.address = address; this.port = port; }
    }
    public static final class Publisher {
        public boolean publish(Listener listener, boolean commands, int port) {
            listener.bind(null, port);
            return true;
        }
        public boolean publish(Listener listener, int port) {
            listener.bind(null, port);
            return true;
        }
        public boolean missing(Listener listener, int port) { return true; }
    }
    static void check() throws Exception {
        String name = Publisher.class.getName().replace('.', '/');
        String type = "L" + Listener.class.getName().replace('.', '/') + ";";
        byte[] original;
        try (var stream = Publisher.class.getResourceAsStream("/" + name + ".class")) {
            original = stream.readAllBytes();
        }
        byte[] bytes = patch(name, "publish,missing", "(" + type + "ZI)Z,(" + type + "I)Z", original);
        Class<?> transformed = new ClassLoader(DirectListenerProbe.class.getClassLoader()) {
            Class<?> make() { return defineClass(Publisher.class.getName(), bytes, 0, bytes.length); }
        }.make();
        Object publisher = transformed.getConstructor().newInstance();
        var listener = new Listener();
        transformed.getMethod("publish", Listener.class, boolean.class, int.class)
            .invoke(publisher, listener, false, 49600);
        verify(listener, 49600);
        transformed.getMethod("publish", Listener.class, int.class).invoke(publisher, listener, 49601);
        verify(listener, 49601);
        if ((Boolean) transformed.getMethod("missing", Listener.class, int.class).invoke(publisher, listener, 49602))
            throw new AssertionError("Unrecognized listener accepted");
    }
    private static void verify(Listener listener, int port) throws Exception {
        if (listener.port != port || !InetAddress.getByName("127.0.0.1").equals(listener.address))
            throw new AssertionError("Wildcard or wrong port");
    }
    private static byte[] patch(String name, String method, String descriptor, byte[] original) {
        System.setProperty(PREFIX + "integratedServerClasses", name);
        System.setProperty(PREFIX + "publishServerMethods", method);
        System.setProperty(PREFIX + "publishServerDescriptors", descriptor);
        try {
            return new PortableDirectListenerTransformer().transform(null, null, name, null, null, original);
        } finally {
            System.clearProperty(PREFIX + "integratedServerClasses");
            System.clearProperty(PREFIX + "publishServerMethods");
            System.clearProperty(PREFIX + "publishServerDescriptors");
        }
    }
    public static void main(String[] args) throws Exception {
        String name = args[1].equals("named") ? CLASS : args[1];
        try (JarFile jar = new JarFile(args[0]); var input = jar.getInputStream(jar.getJarEntry(name + ".class"))) {
            byte[] bytes = patch(name, args[2], args[3], input.readAllBytes());
            ClassNode node = new ClassNode();
            new ClassReader(bytes).accept(node, 0);
            int valid = 0;
            for (MethodNode method : node.methods) if (method.name.equals(args[2]) && method.desc.equals(args[3])) {
                for (AbstractInsnNode instruction : method.instructions.toArray()) {
                    if (instruction instanceof MethodInsnNode call && call.desc.equals("(Ljava/net/InetAddress;I)V")
                        && call.getPrevious().getOpcode() == Opcodes.SWAP
                        && call.getPrevious().getPrevious() instanceof MethodInsnNode address
                        && address.owner.equals("java/net/InetAddress") && address.name.equals("getByName")
                        && address.getPrevious() instanceof LdcInsnNode constant && constant.cst.equals("127.0.0.1")) valid++;
                }
            }
            if (valid != 1) throw new AssertionError("Missing guarded listener " + name);
            System.out.println("PASS " + name + "." + args[2] + args[3]);
        }
    }
}
