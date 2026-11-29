package mcbridge;

public final class GameTask implements Runnable {
    private final long id;
    private static boolean disabled;

    public GameTask(long id) {
        this.id = id;
    }

    @Override
    public void run() {
        synchronized (GameTask.class) {
            if (!disabled) complete(id);
        }
    }

    private static synchronized void disable() {
        disabled = true;
    }

    private static native void complete(long id);
}
