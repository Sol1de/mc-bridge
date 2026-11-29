package java.lang;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.WeakHashMap;

public final class McBridgeTiming {
    // Set by mc-bridge when it defines this class; detects a stale class from an earlier build.
    static String build;
    private static final WeakHashMap<Class<?>, McBridgeTiming> STATES = new WeakHashMap<>();

    volatile int owners;
    volatile float fov = Float.NaN;
    volatile float rate;
    private Throwable failure;
    private Method manager, getRate, setRate;

    static synchronized McBridgeTiming get(Class<?> owner) {
        return STATES.get(owner);
    }

    static synchronized McBridgeTiming add(Class<?> owner) {
        var state = new McBridgeTiming();
        STATES.put(owner, state);
        return state;
    }

    static synchronized void remove(Class<?> owner) {
        STATES.remove(owner);
    }

    void configureTick(Class<?> level, String managerName, Class<?> managerType,
                       String getName, String setName) throws ReflectiveOperationException {
        manager = level.getMethod(managerName);
        getRate = managerType.getMethod(getName);
        setRate = managerType.getMethod(setName, float.class);
    }

    synchronized void setRate(float rate) {
        this.rate = rate;
        failure = null;
    }

    synchronized Throwable takeFailure() {
        var error = failure;
        failure = null;
        return error;
    }

    synchronized void deactivate() {
        owners = 0;
    }

    public static void onTick(Class<?> owner, Object level) {
        var state = get(owner);
        if (state != null && level != null) state.applyRate(level);
    }

    private synchronized void applyRate(Object level) {
        if (owners == 0 || rate <= 0 || failure != null) return;
        try {
            var manager = this.manager.invoke(level);
            if ((float) getRate.invoke(manager) != rate) setRate.invoke(manager, rate);
        } catch (InvocationTargetException error) {
            failure = error.getCause();
        } catch (ReflectiveOperationException error) {
            failure = error;
        }
    }

    public static void recordFov(float fov, Class<?> owner, boolean worldFov) {
        if (worldFov && Float.isFinite(fov)) {
            var state = get(owner);
            if (state != null && state.owners > 0) state.fov = fov;
        }
    }
}
