import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import minecraft.portable.identity.PortablePerPlayerChunksHooks;

/** Reproduces the host report's adapter handoff counts against a native-shaped unwritable channel. */
public final class ChunkBackpressureProbe {
    private static final UUID LOCAL = UUID.fromString("00000000-0000-4000-8000-000000000001");
    private static final int VIEW_DISTANCE = 12;
    private static final int OFFER_COUNT = 453;

    public static void main(String[] args) throws Exception {
        boolean legacy = args[0].equals("legacy");
        check(legacy || args[0].equals("native"), "Unknown probe mode");
        configure(legacy);
        NativeMap map = new NativeMap();
        Player player = new Player(map);
        Channel channel = player.listener.connection.channel;
        check(player.latency == 0, "Fixture no longer represents first join before a keep-alive reply");
        List<Pos> offered = new ArrayList<>();
        for (int x = -VIEW_DISTANCE; x <= VIEW_DISTANCE && offered.size() < OFFER_COUNT; x++) {
            for (int z = -VIEW_DISTANCE; z <= VIEW_DISTANCE && offered.size() < OFFER_COUNT; z++) {
                Chunk chunk = new Chunk(new Pos(x, z));
                offered.add(chunk.getPos());
                Scratch scratch = new Scratch();
                if (PortablePerPlayerChunksHooks.admit(map, player, scratch, chunk)) {
                    map.handChunk(player, scratch, chunk);
                }
            }
        }

        for (int tick = 0; tick < 8; tick++) {
            PortablePerPlayerChunksHooks.deliverHeld(map);
        }
        int held = held(player);
        check(offered.size() == OFFER_COUNT && map.viewDistance == VIEW_DISTANCE,
            "Offer count or native distance changed");
        if (legacy) {
            check(held == OFFER_COUNT && player.received.isEmpty(), "Legacy queue failed to reproduce the reported stall");
            check(channel.checks > 0, "Legacy queue did not reach the game channel");
        } else {
            check(held == 0 && player.received.equals(offered), "Native handoff lost, duplicated or reordered chunks");
            check(channel.checks == 0, "Adapter checked channel writability with pacing disabled");
        }
        System.out.println("CHUNK_HANDOFF_PASSED mode=" + args[0] + " nativeView=" + map.viewDistance
            + " offered=" + offered.size() + " held=" + held + " handed=" + player.received.size());
    }

    private static void configure(boolean legacy) {
        property("localPlayer", LOCAL.toString());
        property("chunkViewDistanceFields", "viewDistance");
        property("playerUuidMethods", "getUUID");
        property("chunkGetPosMethods", "getPos");
        property("chunkPositionMethods", "chunkPosition");
        property("chunkPosXFields", "x");
        property("chunkPosZFields", "z");
        property("playerLoadedChunkMethods", "handChunk");
        property("serverLevelMethods", "serverLevel");
        property("getChunkSourceMethods", "getChunkSource");
        property("chunkMapFields", "map");
        if (legacy) {
            property("chunkPacingEnabled", "true");
            property("chunkBackpressureEnabled", "true");
            property("playerLatencyFields", "latency");
            property("chunkPlayerListenerFields", "listener");
            property("chunkListenerConnectionFields", "connection");
            property("chunkConnectionChannelFields", "channel");
            property("chunkMemoryConnectionMethods", "isMemoryConnection");
        }
    }

    private static void check(boolean value, String message) {
        if (!value) throw new AssertionError(message);
    }

    private static void property(String key, String value) {
        System.setProperty("minecraft.portable.identity." + key, value);
    }

    private static int held(Player player) throws Exception {
        Field held = PortablePerPlayerChunksHooks.class.getDeclaredField("HELD");
        held.setAccessible(true);
        Object pending = ((Map<?, ?>) held.get(null)).get(player.uuid);
        if (pending == null) return 0;
        Field queue = pending.getClass().getDeclaredField("queue");
        queue.setAccessible(true);
        return ((Collection<?>) queue.get(pending)).size();
    }

    public static final class NativeMap {
        public int viewDistance = VIEW_DISTANCE;

        public void handChunk(Player player, Scratch scratch, Chunk chunk) {
            player.received.add(chunk.getPos());
        }
    }

    public static final class Player {
        public final UUID uuid = UUID.fromString("00000000-0000-4000-8000-000000000002");
        public final List<Pos> received = new ArrayList<>();
        public final Listener listener = new Listener();
        public int latency;
        private final Level level;

        Player(NativeMap map) { level = new Level(new Source(map)); }
        public UUID getUUID() { return uuid; }
        public Pos chunkPosition() { return new Pos(0, 0); }
        public Level serverLevel() { return level; }
    }

    public static final class Listener {
        public final Connection connection = new Connection();
    }

    public static final class Connection {
        public final Channel channel = new Channel();
        public boolean isMemoryConnection() { return false; }
    }

    public static final class Channel {
        private int checks;

        public boolean isWritable() {
            checks++;
            return false;
        }
    }

    public record Level(Source source) {
        public Source getChunkSource() { return source; }
    }

    public record Source(NativeMap map) {}
    public record Pos(int x, int z) {}

    public record Chunk(Pos pos) {
        public Pos getPos() { return pos; }
    }

    public static final class Scratch {}
}
