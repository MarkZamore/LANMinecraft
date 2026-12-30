package lanminecraft.qa.world;

import java.lang.reflect.Field;
import java.lang.reflect.Proxy;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.TimeUnit;

/**
 * Same END dispatch point as Forge112SteamQaTickBridge, without installing a
 * test mod. The handler implements Forge's interface in the game class loader.
 * Registration runs on the client queue. Opening a world must run outside
 * Minecraft's synchronized task queue or startup can deadlock.
 */
final class Forge112TickBridge {
    private static final String FML = "net.minecraftforge.fml.common.";
    private static final String EVENTS = FML + "eventhandler.";
    private final ConcurrentLinkedQueue<Runnable> tasks = new ConcurrentLinkedQueue<>();

    void register(ClassLoader loader) throws Exception {
        Class<?> handler = Class.forName(FML + "FMLCommonHandler", false, loader);
        Object bus = handler.getMethod("bus").invoke(handler.getMethod("instance").invoke(null));
        Field id = Class.forName(EVENTS + "EventBus", false, loader).getDeclaredField("busID");
        id.setAccessible(true);
        Class<?> phase = Class.forName(FML + "gameevent.TickEvent$Phase", false, loader);
        Class<?> tick = Class.forName(FML + "gameevent.TickEvent$ClientTickEvent", false, loader);
        Class<?> listener = Class.forName(EVENTS + "IEventListener", false, loader);
        Class<?> priority = Class.forName(EVENTS + "EventPriority", false, loader);
        Object end = phase.getField("END").get(null);
        Field phaseField = tick.getField("phase");
        Object event = tick.getConstructor(phase).newInstance(end);
        Object listeners = tick.getMethod("getListenerList").invoke(event);
        Object hook = Proxy.newProxyInstance(loader, new Class<?>[] {listener}, (self, method, args) -> {
            switch (method.getName()) {
                case "toString": return "LANMinecraft Forge 1.12.2 local world QA";
                case "hashCode": return System.identityHashCode(self);
                case "equals": return self == args[0];
                case "invoke":
                    if (tick.isInstance(args[0]) && phaseField.get(args[0]) == end) {
                        Runnable task = tasks.poll();
                        if (task != null) task.run();
                    }
                    return null;
                default: throw new UnsupportedOperationException(method.getName());
            }
        });
        listeners.getClass().getMethod("register", int.class, priority, listener)
                .invoke(listeners, id.getInt(bus), priority.getField("NORMAL").get(null), hook);
    }

    <T> T next(Callable<T> operation) throws Exception {
        CompletableFuture<T> done = new CompletableFuture<>();
        Runnable task = () -> {
            try { done.complete(operation.call()); }
            catch (Throwable failure) { done.completeExceptionally(failure); }
        };
        tasks.add(task);
        try {
            return done.get(180, TimeUnit.SECONDS);
        } finally {
            tasks.remove(task);
        }
    }
}
