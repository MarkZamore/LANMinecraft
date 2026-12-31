package minecraft.portable.identity;

/** In-memory double for the discovery boundary. No real socket or Steam credential. */
public final class PortableDirectBridgeHooks {
    public static volatile long selected;
    public static boolean active(ClassLoader loader) { return loader != null; }
    public static void guest(long owner, boolean direct) {
        if (!direct) throw new AssertionError("Unexpected Steam fallback");
        selected = owner;
    }
}
