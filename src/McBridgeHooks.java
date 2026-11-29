package java.lang;

public final class McBridgeHooks {
    // Set by mc-bridge when it defines this class; detects a stale class from an earlier build.
    static String build;
    // Token of the mc-bridge library copy driving these hooks (0 when none); copies must not share.
    static long owner;
    private static final Object GATE = new Object();
    private static final ThreadLocal<Object> REPLACEMENT = new ThreadLocal<>();
    private static final ThreadLocal<int[]> IN_TICK = new ThreadLocal<>();
    private static boolean registered;
    private static int inFlight;

    public static void enterTick() {
        int[] depth = IN_TICK.get();
        if (depth == null) {
            depth = new int[1];
            IN_TICK.set(depth);
        }
        depth[0]++;
    }

    public static void exitTick() {
        int[] depth = IN_TICK.get();
        if (depth != null && depth[0] > 0) depth[0]--;
    }

    // Claims (owned) or releases the hooks for token in one step; false when another copy owns them.
    static synchronized boolean claim(long token, boolean owned) {
        if (owner != 0 && owner != token) return false;
        owner = owned ? token : 0;
        return true;
    }

    static void enable() {
        synchronized (GATE) {
            registered = true;
        }
    }

    static boolean disableAndWait(long timeoutMillis) {
        long deadline = System.nanoTime() + timeoutMillis * 1_000_000L;
        synchronized (GATE) {
            registered = false;
            while (inFlight > 0) {
                long remainingNanos = deadline - System.nanoTime();
                if (remainingNanos <= 0) return false;
                long millis = remainingNanos / 1_000_000L;
                int nanos = (int) (remainingNanos % 1_000_000L);
                try {
                    GATE.wait(millis, nanos);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                    return inFlight == 0;
                }
            }
            return true;
        }
    }

    public static void setReplacement(Object packet) {
        REPLACEMENT.set(packet);
    }

    public static void observe(long generation, int kind, float partial) {
        if (kind == 2) {
            int[] depth = IN_TICK.get();
            if (depth != null && depth[0] > 0) return;
        }
        synchronized (GATE) {
            if (!registered) return;
            inFlight++;
        }
        try {
            nativeObserve(generation, kind, partial);
        } finally {
            synchronized (GATE) {
                inFlight--;
                if (inFlight == 0) GATE.notifyAll();
            }
        }
    }

    public static Object intercept(long generation, int kind, Object receiver, Object packet) {
        synchronized (GATE) {
            if (!registered) return packet;
            inFlight++;
        }
        try {
            int action = nativeIntercept(generation, kind, receiver, packet);
            if (action == 1) return null;
            if (action == 2) {
                Object replaced = REPLACEMENT.get();
                return replaced != null ? replaced : packet;
            }
            return packet;
        } finally {
            REPLACEMENT.remove();
            synchronized (GATE) {
                inFlight--;
                if (inFlight == 0) GATE.notifyAll();
            }
        }
    }

    private static native void nativeObserve(long generation, int kind, float partial);

    private static native int nativeIntercept(long generation, int kind, Object receiver, Object packet);
}
