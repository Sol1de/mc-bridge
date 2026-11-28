import java.lang.instrument.Instrumentation;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.IdentityHashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Callable;
import java.util.concurrent.FutureTask;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.DoubleUnaryOperator;
import java.util.zip.ZipFile;
import jdk.internal.org.objectweb.asm.ClassWriter;
import jdk.internal.org.objectweb.asm.Type;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

public final class HookHost {
    private static Instrumentation instrumentation;
    private static volatile Fixture fixture;
    private static native String mappingPlan();
    private static native int nativeRoundTrip();
    private static native void completeNative(int job);
    private static native boolean openCallbacks();
    private static native boolean closeCallbacks();
    private static native int nativeHook();
    private static native boolean verifyTimingArtifact(String profile, ClassLoader loader);
    private static native boolean verifyObserveArtifact(String profile, ClassLoader loader);

    public static void premain(String args, Instrumentation agent) { instrumentation = agent; }

    public static void main(String[] args) throws Exception {
        System.load(Path.of(args[0]).toAbsolutePath().toString());
        check(instrumentation.isRetransformClassesSupported(), "retransformation unavailable");
        Map<String, Path> artifacts = new HashMap<>();
        URL[] libraries = null;
        for (int i = 1; i < args.length; i++) {
            var entry = args[i].split("=", 2);
            check(entry.length == 2, "expected version/launcher/loader=path");
            if (entry[0].equals("--libraries")) libraries = libraries(Path.of(entry[1]));
            else check(artifacts.put(entry[0], Path.of(entry[1])) == null, "duplicate artifact");
        }
        int configurations = 0;
        for (String block : mappingPlan().strip().split("\\R\\R")) {
            var lines = block.split("\\R");
            String profile = lines[0].replace(' ', '/');
            Map<String, HookTransform.Target> targets = new LinkedHashMap<>();
            Map<String, String> classes = new HashMap<>();
            List<String[]> versionChecks = new ArrayList<>();
            for (int i = 1; i < lines.length; i++) {
                var parts = lines[i].split(" ");
                if (parts.length == 2) classes.put(parts[0], parts[1]);
                else if (parts[0].equals("vfield") || parts[0].equals("vmethod")) versionChecks.add(parts);
                else targets.put(parts[0], new HookTransform.Target(parts[0], parts[1], parts[2], parts[3]));
            }
            try (var model = new Fixture(targets, classes)) {
                fixture = model;
                model.verify();
                check(verifyObserveArtifact(profile, model.loader), "production observe hooks on " + profile);
                System.out.println(profile + " fixture OK");
            } finally {
                fixture = null;
            }
            var artifact = artifacts.remove(profile);
            if (artifact != null) auditArtifact(artifact, targets, versionChecks, profile, libraries);
            configurations++;
        }
        check(configurations == 10 && artifacts.isEmpty(), "unexpected matrix");
    }

    private static URL[] libraries(Path path) throws Exception {
        List<Path> jars;
        if (Files.isDirectory(path)) {
            try (var files = Files.walk(path)) {
                jars = files.filter(file -> Files.isRegularFile(file) && file.toString().endsWith(".jar"))
                        .sorted().toList();
            }
        } else {
            Path directory = path.toAbsolutePath().getParent();
            jars = Files.readAllLines(path).stream().filter(line -> !line.isBlank()).map(directory::resolve).toList();
        }
        var urls = new URL[jars.size()];
        for (int i = 0; i < urls.length; i++) {
            check(Files.isRegularFile(jars.get(i)), "missing artifact library " + jars.get(i));
            urls[i] = jars.get(i).toUri().toURL();
        }
        return urls;
    }

    private static byte[] artifactClass(ZipFile zip, String owner) throws java.io.IOException {
        var definition = zip.getEntry(owner + ".class");
        // Lunar's baked class cache uses dotted entry names.
        if (definition == null) definition = zip.getEntry(owner.replace('/', '.'));
        if (definition == null) return null;
        try (var bytes = zip.getInputStream(definition)) { return bytes.readAllBytes(); }
    }

    private static void auditArtifact(Path path, Map<String, HookTransform.Target> targets,
                                      List<String[]> versionChecks, String profile,
                                      URL[] libraries) throws Exception {
        String expectedVersion = profile.split("/", 2)[0];
        try (var zip = new ZipFile(path.toFile())) {
            var versionEntry = zip.getEntry("version.json");
            if (versionEntry != null) {
                try (var stream = zip.getInputStream(versionEntry)) {
                    String json = new String(stream.readAllBytes(), java.nio.charset.StandardCharsets.UTF_8);
                    String needle = "\"id\": \"" + expectedVersion + "\"";
                    String compact = "\"id\":\"" + expectedVersion + "\"";
                    check(json.contains(needle) || json.contains(compact),
                            profile + " version.json mismatch");
                }
            }
            for (var check : versionChecks) {
                boolean isField = check[0].equals("vfield");
                String owner = check[2];
                String memberName = check[3];
                String memberDesc = check[4];
                byte[] bytes = artifactClass(zip, owner);
                check(bytes != null, profile + " missing " + owner);
                boolean[] found = { false };
                new jdk.internal.org.objectweb.asm.ClassReader(bytes).accept(
                        new jdk.internal.org.objectweb.asm.ClassVisitor(ASM9) {
                            @Override
                            public jdk.internal.org.objectweb.asm.FieldVisitor visitField(
                                    int access, String name, String desc, String sig, Object val) {
                                if (isField && memberName.equals(name) && memberDesc.equals(desc)) found[0] = true;
                                return null;
                            }

                            @Override
                            public jdk.internal.org.objectweb.asm.MethodVisitor visitMethod(
                                    int access, String name, String desc, String sig, String[] ex) {
                                if (!isField && memberName.equals(name) && memberDesc.equals(desc)) found[0] = true;
                                return null;
                            }
                        },
                        jdk.internal.org.objectweb.asm.ClassReader.SKIP_CODE
                                | jdk.internal.org.objectweb.asm.ClassReader.SKIP_DEBUG
                                | jdk.internal.org.objectweb.asm.ClassReader.SKIP_FRAMES);
                check(found[0], profile + " version descriptor mismatch for " + check[1] + " " + memberName + memberDesc);
            }
            for (var entry : byOwner(targets).entrySet()) {
                byte[] bytes = artifactClass(zip, entry.getKey());
                check(bytes != null, profile + " missing " + entry.getKey());
                HookTransform.rewrite(bytes, entry.getValue(), 0);
            }
            System.out.println(profile + " artifact bytecode OK");
            if (libraries != null) verifyLoadedArtifact(zip, targets, libraries, profile);
        }
        if (libraries != null) System.out.println(profile + " artifact live dispatch/install/restore OK");
    }

    private static void verifyLoadedArtifact(ZipFile zip, Map<String, HookTransform.Target> targets, URL[] libraries,
                                             String profile)
            throws Exception {
        try (var loader = new URLClassLoader(libraries, HookHost.class.getClassLoader()) {
            @Override protected Class<?> findClass(String name) throws ClassNotFoundException {
                try {
                    byte[] bytes = artifactClass(zip, name.replace('.', '/'));
                    if (bytes == null) return super.findClass(name);
                    return defineClass(name, bytes, 0, bytes.length);
                } catch (java.io.IOException e) { throw new ClassNotFoundException(name, e); }
            }

            Class<?> schedulerType(Class<?> owner) {
                byte[] bytes = HookScheduler.subclassBytes(owner);
                return defineClass(null, bytes, 0, bytes.length);
            }
        }) {
            var same = targets.get("same");
            var execute = targets.get("execute");
            var loop = loader.loadClass(same.owner().replace('/', '.'));
            check(loop.getClassLoader() == loader, "wrong artifact classloader for " + loop.getName());
            HookScheduler.verify(loop, loader.schedulerType(loop), same.name(), execute.name());
            var hooks = new LinkedHashMap<Class<?>, List<HookTransform.Target>>();
            for (var entry : byOwner(targets).entrySet()) {
                var methods = entry.getValue().stream().filter(HookTransform.Target::isHook).toList();
                var owner = Class.forName(entry.getKey().replace('/', '.'), false, loader);
                if (!methods.isEmpty()) hooks.put(owner, methods);
            }
            var owners = hooks.keySet().toArray(Class<?>[]::new);
            var transformer = new HookTransform(hooks, 0);
            instrumentation.addTransformer(transformer, true);
            boolean retransformed = false;
            try {
                instrumentation.retransformClasses(owners);
                retransformed = true;
                transformer.verifyInstalled();
                for (var owner : owners) {
                    check(owner.getClassLoader() == loader, "wrong artifact classloader for " + owner.getName());
                    check(Class.forName(HookHost.class.getName(), false, owner.getClassLoader()) == HookHost.class
                            && owner.getModule().canRead(HookHost.class.getModule()),
                            "hook trampoline is not visible from " + owner.getName());
                }
            } finally {
                instrumentation.removeTransformer(transformer);
                if (retransformed) instrumentation.retransformClasses(owners);
            }
            check(verifyTimingArtifact(profile, loader), "production timing hooks on " + profile);
            check(verifyObserveArtifact(profile, loader), "production observe hooks on " + profile);
        }
    }

    static Map<String, List<HookTransform.Target>> byOwner(Map<String, HookTransform.Target> targets) {
        var owners = new LinkedHashMap<String, List<HookTransform.Target>>();
        for (var target : targets.values()) {
            owners.computeIfAbsent(target.owner(), key -> new ArrayList<>()).add(target);
        }
        return owners;
    }

    static void check(boolean condition, String message) {
        if (!condition) throw new AssertionError(message);
    }

    // Called through jvm-link on an initially detached Rust thread, and re-entered on the game thread.
    public static void submit(int job) {
        check(!fixture.sameThread(), "native submitter is the game thread");
        fixture.dispatch(() -> completeNative(job));
    }

    public static int inline() {
        var f = fixture;
        check(f.sameThread(), "native callback on the wrong thread");
        int[] value = { 0 };
        f.dispatch(() -> value[0] = 42);
        if (f.insideNativeCallback != null) f.insideNativeCallback.run();
        return value[0];
    }

    public static void observe(int generation, String event, float partial) {
        var f = fixture;
        if (generation == 0 || f == null || !f.sameThread() || generation != f.activeGeneration) return;
        if (event.equals("frame")) {
            if (!f.world) return;
            check(f.crosshair == partial, "pick return and partial tick");
        }
        check(nativeHook() == 42, "native observer on the game thread");
        f.trace.add(event);
    }

    public static Object intercept(int generation, String event, Object receiver, Object packet) {
        var f = fixture;
        if (generation == 0 || f == null || !f.sameThread() || generation != f.activeGeneration
                || !f.packetsSubscribed || f.listener == null || receiver != f.listener) return packet;
        if (event.equals("send") && !f.outgoing.isInstance(packet)) return packet;
        var bypass = f.bypass;
        if (bypass != null && bypass.event.equals(event) && bypass.receiver == receiver && bypass.packet == packet) {
            f.bypass = null;
            return packet;
        }
        check(nativeHook() == 42, "native packet callback on the game thread");
        f.trace.add(event);
        PacketKind kind = PacketKind.of(event);
        int original = f.payload.get(packet);
        double proposed = switch (kind) {
            case ENTITY_MOTION -> f.motionMutation.applyAsDouble(original);
            case MOVE_PLAYER -> f.outgoingMutation.applyAsDouble(original);
            case ENTITY_POSITION -> original;
        };
        if (!Double.isFinite(proposed)) {
            f.subscriptionErrors.add(kind);
            return packet;
        }
        if (f.decision == Decision.DROP) return null;
        if (proposed != original) {
            if (kind == PacketKind.ENTITY_MOTION) packet = f.packet("motion", (int) proposed);
            else f.payload.put(packet, (int) proposed);
        }
        if (f.decision == Decision.PASS) return packet;
        f.held.add(new Held(event, receiver, packet));
        return null;
    }

    private enum Decision { PASS, DROP, HOLD }

    private enum PacketKind {
        ENTITY_MOTION, ENTITY_POSITION, MOVE_PLAYER;

        static PacketKind of(String event) {
            return switch (event) {
                case "motion" -> ENTITY_MOTION;
                case "teleport", "move", "sync" -> ENTITY_POSITION;
                case "send" -> MOVE_PLAYER;
                default -> throw new AssertionError(event);
            };
        }
    }

    private record Held(String event, Object receiver, Object packet) {}

    public static Object body(String event, Object receiver, Object argument) {
        var f = fixture;
        switch (event) {
            case "same": return Thread.currentThread() == f.gameThread;
            case "execute":
                if (f.sameThread()) ((Runnable) argument).run();
                else f.loop.execute((Runnable) argument);
                return null;
            case "tick":
                f.ticks++;
                if (f.world && !f.riding) f.call("pre", f.player);
                if (f.insideTick != null) f.insideTick.run();
                return null;
            case "pre":
                f.call("send", f.listener, f.packet("outgoing", 1));
                return null;
            case "frame":
                f.crosshair = (float) argument;
                return null;
            default:
                if (!event.equals("send") && !f.sameThread()) {
                    f.execute(() -> f.call(event, receiver, argument));
                    return null;
                }
                f.trace.add("body:" + event + ":" + f.payload.get(argument));
                if (event.equals("send") && f.payload.get(argument) == 12) {
                    f.call("send", receiver, f.packet("outgoing", 7));
                }
                return null;
        }
    }

    private static final class Fixture implements AutoCloseable {
        private final ScheduledThreadPoolExecutor loop = new ScheduledThreadPoolExecutor(1);
        final ClassLoader loader;
        private final Thread gameThread;
        private final Map<String, Method> methods = new HashMap<>();
        private final Map<Class<?>, List<HookTransform.Target>> hooks = new LinkedHashMap<>();
        private final Object client, player, renderer;
        private Object listener;
        private final Class<?> outgoing;
        private final Map<Object, Integer> payload = new IdentityHashMap<>();
        private final List<String> trace = new ArrayList<>();
        private final List<Held> held = new ArrayList<>();
        private final List<PacketKind> subscriptionErrors = new ArrayList<>();
        private final DoubleUnaryOperator defaultMotion = value -> value == 3 ? 0 : value;
        private final DoubleUnaryOperator defaultOutgoing = value -> value + 10;
        private DoubleUnaryOperator motionMutation = defaultMotion;
        private DoubleUnaryOperator outgoingMutation = defaultOutgoing;
        private Decision decision = Decision.PASS;
        private HookTransform transformer;
        private Held bypass;
        private int generation, activeGeneration, ticks;
        private boolean packetsSubscribed, world, riding;
        private Runnable insideTick, insideNativeCallback;
        private float crosshair;

        Fixture(Map<String, HookTransform.Target> targets, Map<String, String> classes) throws Exception {
            var owners = byOwner(targets);
            var parents = Map.of(targets.get("tick").owner(), targets.get("execute").owner(),
                    classes.get("listener"), targets.get("send").owner(),
                    classes.get("outgoing"), argument(targets.get("send")).getInternalName());
            Map<String, byte[]> definitions = new HashMap<>();
            for (String type : classes.values()) {
                owners.putIfAbsent(type, List.of());
            }
            for (var target : targets.values()) {
                for (Type arg : Type.getArgumentTypes(target.descriptor())) {
                    if (arg.getSort() == Type.OBJECT && !arg.getInternalName().startsWith("java/")) {
                        owners.putIfAbsent(arg.getInternalName(), List.of());
                    }
                }
            }
            owners.forEach((owner, members) -> definitions.put(owner,
                    fixtureBytes(owner, parents.getOrDefault(owner, "java/lang/Object"), members)));
            var loader = new ClassLoader(HookHost.class.getClassLoader()) {
                @Override protected Class<?> findClass(String name) throws ClassNotFoundException {
                    byte[] bytes = definitions.get(name.replace('.', '/'));
                    if (bytes == null) throw new ClassNotFoundException(name);
                    return defineClass(name, bytes, 0, bytes.length);
                }
            };
            this.loader = loader;
            for (var target : targets.values()) {
                var owner = loader.loadClass(target.owner().replace('/', '.'));
                var signature = java.lang.invoke.MethodType.fromMethodDescriptorString(target.descriptor(), loader);
                methods.put(target.event(), owner.getDeclaredMethod(target.name(), signature.parameterArray()));
                if (target.isHook()) hooks.computeIfAbsent(owner, key -> new ArrayList<>()).add(target);
            }
            client = instance(methods.get("tick").getDeclaringClass());
            player = instance(methods.get("pre").getDeclaringClass());
            renderer = instance(methods.get("frame").getDeclaringClass());
            listener = instance(loader.loadClass(classes.get("listener").replace('/', '.')));
            outgoing = loader.loadClass(classes.get("outgoing").replace('/', '.'));
            gameThread = onGame(Thread::currentThread);
        }

        private void install() throws Exception {
            HookTransform candidate = new HookTransform(hooks, ++generation);
            instrumentation.addTransformer(candidate, true);
            transformer = candidate;
            try {
                instrumentation.retransformClasses(hooks.keySet().toArray(Class<?>[]::new));
                candidate.verifyInstalled();
                if (!openCallbacks()) throw new IllegalStateException("open native callbacks");
                packetsSubscribed = true;
                activeGeneration = generation;
            } catch (Exception failure) {
                remove();
                throw failure;
            }
        }

        void remove() {
            activeGeneration = 0;
            if (transformer == null) return;
            unsubscribePackets();
            instrumentation.removeTransformer(transformer);
            try {
                instrumentation.retransformClasses(hooks.keySet().toArray(Class<?>[]::new));
                if (!closeCallbacks()) throw new IllegalStateException("close native callbacks");
                transformer = null;
            } catch (Exception e) {
                throw new IllegalStateException("restore original methods", e);
            }
        }

        private void unsubscribePackets() {
            packetsSubscribed = false;
            releaseHeld(null);
        }

        private void closeServerConnection() {
            listener = null;
            held.clear();
        }

        private void releaseHeld(PacketKind kind) {
            var pending = new ArrayList<Held>();
            held.removeIf(item -> {
                if (kind != null && PacketKind.of(item.event) != kind) return false;
                pending.add(item);
                return true;
            });
            for (var item : pending) {
                if (item.receiver != listener) continue;
                bypass = item;
                try { call(item.event, item.receiver, item.packet); }
                finally { bypass = null; }
            }
        }

        void verify() throws Exception {
            check(nativeRoundTrip() == 42, "native scheduler result");
            onGame(() -> {
                call("tick", client);
                check(trace.isEmpty(), "unmodified tick");
                install();
                call("tick", client);
                expect("tick");
                call("frame", renderer, 0.25f);
                expect();
                world = true;
                call("tick", client);
                expect("pre", "send", "body:send:11", "tick");
                riding = true;
                call("tick", client);
                expect("tick");
                call("frame", renderer, 0.375f);
                expect("frame");
                call("send", listener, packet("generic", 9));
                expect("body:send:9");
                call("send", instance(listener.getClass()), packet("outgoing", 9));
                expect("body:send:9");
                call("motion", listener, packet("motion", 3));
                expect("motion", "body:motion:0");
                for (String event : List.of("teleport", "move", "sync")) {
                    if (methods.containsKey(event)) {
                        call(event, listener, packet(event, 5));
                        expect(event, "body:" + event + ":5");
                    }
                }
                decision = Decision.HOLD;
                call("motion", listener, packet("motion", 3));
                call("send", listener, packet("outgoing", 2));
                call("send", listener, packet("outgoing", 4));
                expect("motion", "send", "send");
                decision = Decision.PASS;
                releaseHeld(PacketKind.MOVE_PLAYER);
                expect("body:send:12", "send", "body:send:17", "body:send:14");
                releaseHeld(PacketKind.ENTITY_MOTION);
                expect("body:motion:0");
                verifyPacketLifecycle();
                return null;
            });
            Object incoming = onGame(() -> packet("motion", 3));
            call("motion", listener, incoming);
            onGame(() -> {
                expect("motion", "body:motion:0");
                world = false;
                return null;
            });
            verifyCadence();
            onGame(() -> {
                decision = Decision.HOLD;
                call("send", listener, packet("outgoing", 5));
                expect("send");
                insideTick = () -> {
                    remove();
                    remove();
                    try { install(); }
                    catch (Exception e) { throw new AssertionError(e); }
                };
                call("tick", client); // An obsolete frame returns after a new installation is active.
                expect("body:send:15");
                insideTick = null;
                remove();
                world = true;
                riding = false;
                call("tick", client);
                expect("body:send:1");
                install();
                decision = Decision.PASS;
                call("tick", client);
                expect("pre", "send", "body:send:11", "tick");

                decision = Decision.HOLD;
                call("send", listener, packet("outgoing", 6));
                expect("send");
                insideNativeCallback = () -> {
                    // execute may run inline here, while jvm-link still owns the callback scope.
                    loop.execute(this::remove);
                    check(activeGeneration != 0, "disconnect ran inside its native callback");
                };
                call("frame", renderer, 0.5f);
                insideNativeCallback = null;
                expect("frame");
                return null;
            });
            onGame(() -> {
                check(transformer == null && activeGeneration == 0, "deferred disconnect did not finish");
                call("tick", client);
                expect("body:send:16", "body:send:1");
                return null;
            });
        }

        private void verifyPacketLifecycle() {
            decision = Decision.DROP;
            call("send", listener, packet("outgoing", 8));
            expect("send");

            motionMutation = value -> Double.NaN;
            outgoingMutation = value -> Double.POSITIVE_INFINITY;
            decision = Decision.HOLD;
            call("motion", listener, packet("motion", 3));
            call("send", listener, packet("outgoing", 8));
            expect("motion", "body:motion:3", "send", "body:send:8");
            check(subscriptionErrors.equals(List.of(PacketKind.ENTITY_MOTION, PacketKind.MOVE_PLAYER)),
                    "invalid mutations reported to the subscription");
            check(held.isEmpty(), "invalid mutations override Hold");
            motionMutation = defaultMotion;
            outgoingMutation = defaultOutgoing;

            call("teleport", listener, packet("teleport", 5));
            call("move", listener, packet("move", 6));
            expect("teleport", "move");
            releaseHeld(PacketKind.ENTITY_POSITION);
            expect("body:teleport:5", "body:move:6");

            call("motion", listener, packet("motion", 3));
            call("send", listener, packet("outgoing", 4));
            expect("motion", "send");
            var listenerType = listener.getClass();
            closeServerConnection();
            listener = instance(listenerType);
            releaseHeld(PacketKind.MOVE_PLAYER);
            releaseHeld(PacketKind.ENTITY_MOTION);
            expect();

            call("send", listener, packet("outgoing", 4));
            expect("send");
            unsubscribePackets();
            expect("body:send:14");
            call("send", listener, packet("outgoing", 4));
            expect("body:send:4");
            packetsSubscribed = true;
            decision = Decision.PASS;
        }

        private void verifyCadence() throws Exception {
            int previousTicks = onGame(() -> ticks);
            long start = System.nanoTime();
            var ticking = loop.scheduleAtFixedRate(() -> call("tick", client), 0, 50, TimeUnit.MILLISECONDS);
            try {
                Thread.sleep(1100);
                long submitted = System.nanoTime();
                long[] counted = new long[1];
                int count = onGame(() -> {
                    counted[0] = System.nanoTime();
                    int observed = trace.size();
                    check(observed == ticks - previousTicks && trace.stream().allMatch("tick"::equals),
                            "one event per title-screen tick");
                    trace.clear();
                    return observed;
                });
                // A loaded machine oversleeps; fixed-rate scheduling still runs one tick per elapsed 50 ms slot.
                long min = (submitted - start) / 50_000_000L, max = (counted[0] - start) / 50_000_000L + 2;
                check(count >= min && count <= max, "fixture expected 20 ticks/s, got " + count + " ticks in "
                        + (counted[0] - start) / 1_000_000L + " ms (expected " + min + ".." + max + ")");
            } finally {
                ticking.cancel(false);
            }
            onGame(() -> { trace.clear(); return null; });
        }

        boolean sameThread() { return (boolean) call("same", client); }
        void execute(Runnable task) { call("execute", client, task); }
        void dispatch(Runnable task) { if (sameThread()) task.run(); else execute(task); }

        Object call(String event, Object receiver, Object... args) {
            try { return methods.get(event).invoke(receiver, args); }
            catch (InvocationTargetException e) { throw new AssertionError(event, e.getCause()); }
            catch (ReflectiveOperationException e) { throw new AssertionError(event, e); }
        }

        Object packet(String kind, int value) {
            Class<?> type = switch (kind) {
                case "outgoing" -> outgoing;
                case "generic" -> methods.get("send").getParameterTypes()[0];
                default -> methods.get(kind).getParameterTypes()[0];
            };
            Object packet = instance(type);
            payload.put(packet, value);
            return packet;
        }

        void expect(String... expected) {
            check(trace.equals(List.of(expected)), "expected " + List.of(expected) + ", got " + trace);
            trace.clear();
        }

        <T> T onGame(Callable<T> task) throws Exception {
            var future = new FutureTask<>(task);
            loop.execute(future);
            return future.get(5, TimeUnit.SECONDS);
        }

        @Override public void close() {
            try { onGame(() -> { remove(); return null; }); }
            catch (Exception e) { throw new IllegalStateException("fixture shutdown", e); }
            finally { loop.shutdownNow(); }
        }
    }

    private static Object instance(Class<?> type) {
        try { return type.getConstructor().newInstance(); }
        catch (ReflectiveOperationException e) { throw new AssertionError(type.getName(), e); }
    }

    private static Type argument(HookTransform.Target target) {
        return Type.getArgumentTypes(target.descriptor())[0];
    }

    private static byte[] fixtureBytes(String owner, String parent, List<HookTransform.Target> methods) {
        var writer = new ClassWriter(ClassWriter.COMPUTE_MAXS);
        writer.visit(V21, ACC_PUBLIC | ACC_SUPER, owner, null, parent, null);
        var ctor = writer.visitMethod(ACC_PUBLIC, "<init>", "()V", null, null);
        ctor.visitCode();
        ctor.visitVarInsn(ALOAD, 0);
        ctor.visitMethodInsn(INVOKESPECIAL, parent, "<init>", "()V", false);
        ctor.visitInsn(RETURN);
        ctor.visitMaxs(0, 0);
        ctor.visitEnd();
        for (var target : methods) {
            var method = writer.visitMethod(ACC_PUBLIC, target.name(), target.descriptor(), null, null);
            method.visitCode();
            method.visitLdcInsn(target.event());
            method.visitVarInsn(ALOAD, 0);
            if (target.event().equals("frame")) {
                method.visitVarInsn(FLOAD, 1);
                method.visitMethodInsn(INVOKESTATIC, "java/lang/Float", "valueOf", "(F)Ljava/lang/Float;", false);
            } else if (Type.getArgumentTypes(target.descriptor()).length == 0) {
                method.visitInsn(ACONST_NULL);
            } else {
                method.visitVarInsn(ALOAD, 1);
            }
            method.visitMethodInsn(INVOKESTATIC, "HookHost", "body",
                    "(Ljava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;", false);
            if (target.event().equals("same")) {
                method.visitTypeInsn(CHECKCAST, "java/lang/Boolean");
                method.visitMethodInsn(INVOKEVIRTUAL, "java/lang/Boolean", "booleanValue", "()Z", false);
                method.visitInsn(IRETURN);
            } else {
                method.visitInsn(POP);
                if (target.event().equals("frame")) {
                    method.visitInsn(ICONST_0);
                    method.visitVarInsn(ISTORE, 1);
                }
                method.visitInsn(RETURN);
            }
            method.visitMaxs(0, 0);
            method.visitEnd();
        }
        writer.visitEnd();
        return writer.toByteArray();
    }
}
