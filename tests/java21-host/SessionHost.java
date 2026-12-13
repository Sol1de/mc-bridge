import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.CountDownLatch;

public final class SessionHost {
    private static native boolean checkSessionLifecycle();
    private static native boolean checkRejectedConnect();
    private static native boolean checkConnectionFailedCleanup();
    private static native boolean checkJavaExceptionConversion();
    private static native boolean checkPartialInitCleanup();
    private static native boolean checkBusyDisconnect();
    private static native boolean checkDetectedEnvironment(
            String expectedVersion,
            String expectedLauncher,
            String expectedLoader,
            String extraGameClass);
    private static native boolean checkUnsupportedEnvironment(
            boolean expectDetected,
            String expectedVersion,
            String expectedLauncher,
            String expectedLoader,
            String expectedReasonSubstr,
            String forbiddenReasonSubstr);
    private static native boolean checkMemberResolution121();
    private static native boolean checkMemberResolution12111();
    private static native boolean checkSignatureMismatchAndAbsent();
    private static native boolean checkSessionCacheOnActiveLoader(int expectedEntityId);

    public static final class BrokenMessageException extends RuntimeException {
        @Override
        public String getMessage() {
            throw new IllegalStateException("getMessage failed");
        }
    }

    public static void throwWithMessage() {
        throw new IllegalStateException("session boom");
    }

    public static void throwWithoutMessage() {
        throw new IllegalArgumentException();
    }

    public static void throwWithBrokenMessage() {
        throw new BrokenMessageException();
    }

    /** Synthesizes a minimal valid Java 21 public class extending java/lang/Object. */
    private static byte[] minimalClassBytes(String internalName) {
        try {
            ByteArrayOutputStream baos = new ByteArrayOutputStream();
            DataOutputStream out = new DataOutputStream(baos);
            out.writeInt(0xCAFEBABE);
            out.writeShort(0);   // minor_version
            out.writeShort(65);  // major_version (Java 21)
            out.writeShort(5);   // constant_pool_count (indices 1..4)

            // #1: Utf8 internalName
            out.writeByte(1);
            out.writeUTF(internalName);
            // #2: Class #1
            out.writeByte(7);
            out.writeShort(1);
            // #3: Utf8 java/lang/Object
            out.writeByte(1);
            out.writeUTF("java/lang/Object");
            // #4: Class #3
            out.writeByte(7);
            out.writeShort(3);

            out.writeShort(0x0021); // ACC_PUBLIC | ACC_SUPER
            out.writeShort(2);      // this_class
            out.writeShort(4);      // super_class
            out.writeShort(0);      // interfaces_count
            out.writeShort(0);      // fields_count
            out.writeShort(0);      // methods_count
            out.writeShort(0);      // attributes_count
            out.flush();
            return baos.toByteArray();
        } catch (IOException e) {
            throw new AssertionError(e);
        }
    }

    /** Minimal Java 21 classfile builder for synthetic member-resolution fixtures (no external deps). */
    private static final class ClassFileBuilder {
        static final int ACC_PUBLIC = 0x0001;
        static final int ACC_STATIC = 0x0008;
        static final int ACC_SUPER = 0x0020;

        private final String internalName;
        private final java.util.List<byte[]> pool = new java.util.ArrayList<>();
        private final Map<String, Integer> poolIndex = new HashMap<>();
        private final java.util.List<int[]> fields = new java.util.ArrayList<>();
        private final java.util.List<MethodDef> methods = new java.util.ArrayList<>();

        private static final class MethodDef {
            final int flags;
            final int nameIdx;
            final int descIdx;
            final int maxStack;
            final int maxLocals;
            final byte[] code;

            MethodDef(int flags, int nameIdx, int descIdx, int maxStack, int maxLocals, byte[] code) {
                this.flags = flags;
                this.nameIdx = nameIdx;
                this.descIdx = descIdx;
                this.maxStack = maxStack;
                this.maxLocals = maxLocals;
                this.code = code;
            }
        }

        ClassFileBuilder(String internalName) {
            this.internalName = internalName;
            addDefaultCtor();
        }

        private int addPoolEntry(String key, byte[] entry, boolean twoSlots) {
            Integer existing = poolIndex.get(key);
            if (existing != null) {
                return existing;
            }
            int idx = pool.size() + 1;
            pool.add(entry);
            if (twoSlots) {
                pool.add(null);
            }
            poolIndex.put(key, idx);
            return idx;
        }

        private int utf8(String s) {
            try {
                ByteArrayOutputStream b = new ByteArrayOutputStream();
                DataOutputStream d = new DataOutputStream(b);
                d.writeByte(1);
                d.writeUTF(s);
                return addPoolEntry("U:" + s, b.toByteArray(), false);
            } catch (IOException e) {
                throw new AssertionError(e);
            }
        }

        private int classRef(String internal) {
            int nameIdx = utf8(internal);
            return addPoolEntry("C:" + internal, new byte[]{7, (byte) (nameIdx >> 8), (byte) nameIdx}, false);
        }

        private int nameAndType(String name, String desc) {
            int n = utf8(name);
            int d = utf8(desc);
            return addPoolEntry("NT:" + name + ":" + desc,
                    new byte[]{12, (byte) (n >> 8), (byte) n, (byte) (d >> 8), (byte) d}, false);
        }

        private int fieldRef(String owner, String name, String desc) {
            int c = classRef(owner);
            int nt = nameAndType(name, desc);
            return addPoolEntry("F:" + owner + "." + name + ":" + desc,
                    new byte[]{9, (byte) (c >> 8), (byte) c, (byte) (nt >> 8), (byte) nt}, false);
        }

        private int methodRef(String owner, String name, String desc) {
            int c = classRef(owner);
            int nt = nameAndType(name, desc);
            return addPoolEntry("M:" + owner + "." + name + ":" + desc,
                    new byte[]{10, (byte) (c >> 8), (byte) c, (byte) (nt >> 8), (byte) nt}, false);
        }

        private int intConst(int val) {
            return addPoolEntry("I:" + val, new byte[]{
                    3, (byte) (val >> 24), (byte) (val >> 16), (byte) (val >> 8), (byte) val
            }, false);
        }

        private int floatConst(float val) {
            int bits = Float.floatToRawIntBits(val);
            return addPoolEntry("FL:" + bits, new byte[]{
                    4, (byte) (bits >> 24), (byte) (bits >> 16), (byte) (bits >> 8), (byte) bits
            }, false);
        }

        private int doubleConst(double val) {
            long bits = Double.doubleToRawLongBits(val);
            return addPoolEntry("D:" + bits, new byte[]{
                    6,
                    (byte) (bits >> 56), (byte) (bits >> 48), (byte) (bits >> 40), (byte) (bits >> 32),
                    (byte) (bits >> 24), (byte) (bits >> 16), (byte) (bits >> 8), (byte) bits
            }, true);
        }

        private int stringConst(String s) {
            int u = utf8(s);
            return addPoolEntry("S:" + s, new byte[]{8, (byte) (u >> 8), (byte) u}, false);
        }

        private static int argLocals(int flags, String desc) {
            int locals = (flags & ACC_STATIC) != 0 ? 0 : 1;
            int i = 1; // skip '('
            while (desc.charAt(i) != ')') {
                char c = desc.charAt(i);
                if (c == 'D' || c == 'J') {
                    locals += 2;
                    i++;
                } else if (c == 'L') {
                    locals += 1;
                    i = desc.indexOf(';', i) + 1;
                } else if (c == '[') {
                    locals += 1;
                    while (desc.charAt(i) == '[') i++;
                    if (desc.charAt(i) == 'L') {
                        i = desc.indexOf(';', i) + 1;
                    } else {
                        i++;
                    }
                } else {
                    locals += 1;
                    i++;
                }
            }
            return locals;
        }

        private void addDefaultCtor() {
            int objInit = methodRef("java/lang/Object", "<init>", "()V");
            byte[] code = new byte[]{
                    0x2A, // aload_0
                    (byte) 0xB7, (byte) (objInit >> 8), (byte) objInit, // invokespecial
                    (byte) 0xB1 // return
            };
            methods.add(new MethodDef(ACC_PUBLIC, utf8("<init>"), utf8("()V"), 1, 1, code));
        }

        ClassFileBuilder field(int flags, String name, String desc) {
            fields.add(new int[]{flags, utf8(name), utf8(desc)});
            return this;
        }

        ClassFileBuilder returnInt(int flags, String name, String desc, int value) {
            int c = intConst(value);
            byte[] code = new byte[]{
                    0x13, (byte) (c >> 8), (byte) c, // ldc_w
                    (byte) 0xAC // ireturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 1, argLocals(flags, desc), code));
            return this;
        }

        ClassFileBuilder returnByte(int flags, String name, String desc, byte value) {
            byte[] code = new byte[]{
                    0x10, value, // bipush
                    (byte) 0xAC  // ireturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 1, argLocals(flags, desc), code));
            return this;
        }

        ClassFileBuilder returnFloat(int flags, String name, String desc, float value) {
            int c = floatConst(value);
            byte[] code = new byte[]{
                    0x13, (byte) (c >> 8), (byte) c, // ldc_w
                    (byte) 0xAE // freturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 1, argLocals(flags, desc), code));
            return this;
        }

        /** Checks arg1 is non-null via Objects.requireNonNull, then returns float value. */
        ClassFileBuilder requireNonNullArg1AndReturnFloat(int flags, String name, String desc, float value) {
            int req = methodRef("java/util/Objects", "requireNonNull", "(Ljava/lang/Object;)Ljava/lang/Object;");
            int c = floatConst(value);
            byte[] code = new byte[]{
                    0x2B, // aload_1
                    (byte) 0xB8, (byte) (req >> 8), (byte) req, // invokestatic requireNonNull
                    0x57, // pop
                    0x13, (byte) (c >> 8), (byte) c, // ldc_w
                    (byte) 0xAE // freturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 1, argLocals(flags, desc), code));
            return this;
        }

        ClassFileBuilder returnDouble(int flags, String name, String desc, double value) {
            int c = doubleConst(value);
            byte[] code = new byte[]{
                    0x14, (byte) (c >> 8), (byte) c, // ldc2_w
                    (byte) 0xAF // dreturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 2, argLocals(flags, desc), code));
            return this;
        }

        ClassFileBuilder returnNewObject(int flags, String name, String desc, String targetClass) {
            int cls = classRef(targetClass);
            int init = methodRef(targetClass, "<init>", "()V");
            byte[] code = new byte[]{
                    (byte) 0xBB, (byte) (cls >> 8), (byte) cls, // new
                    0x59, // dup
                    (byte) 0xB7, (byte) (init >> 8), (byte) init, // invokespecial <init>
                    (byte) 0xB0 // areturn
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 2, argLocals(flags, desc), code));
            return this;
        }

        ClassFileBuilder throwIllegalState(int flags, String name, String desc, String message) {
            int ex = classRef("java/lang/IllegalStateException");
            int msg = stringConst(message);
            int init = methodRef("java/lang/IllegalStateException", "<init>", "(Ljava/lang/String;)V");
            byte[] code = new byte[]{
                    (byte) 0xBB, (byte) (ex >> 8), (byte) ex, // new
                    0x59, // dup
                    0x13, (byte) (msg >> 8), (byte) msg, // ldc_w
                    (byte) 0xB7, (byte) (init >> 8), (byte) init, // invokespecial
                    (byte) 0xBF // athrow
            };
            methods.add(new MethodDef(flags, utf8(name), utf8(desc), 3, argLocals(flags, desc), code));
            return this;
        }

        /** Adds `<init>(DDD)V` setting fields x, y, z (used for Vec3 constructor test). */
        ClassFileBuilder vec3Ctor() {
            int objInit = methodRef("java/lang/Object", "<init>", "()V");
            int fx = fieldRef(internalName, "x", "D");
            int fy = fieldRef(internalName, "y", "D");
            int fz = fieldRef(internalName, "z", "D");
            byte[] code = new byte[]{
                    0x2A, (byte) 0xB7, (byte) (objInit >> 8), (byte) objInit, // super()
                    0x2A, 0x27, (byte) 0xB5, (byte) (fx >> 8), (byte) fx,     // this.x = dload_1
                    0x2A, 0x29, (byte) 0xB5, (byte) (fy >> 8), (byte) fy,     // this.y = dload_3
                    0x2A, 0x18, 0x05, (byte) 0xB5, (byte) (fz >> 8), (byte) fz, // this.z = dload 5
                    (byte) 0xB1 // return
            };
            methods.add(new MethodDef(ACC_PUBLIC, utf8("<init>"), utf8("(DDD)V"), 3, 7, code));
            return this;
        }

        byte[] build() {
            int thisCls = classRef(internalName);
            int superCls = classRef("java/lang/Object");
            int codeAttr = utf8("Code");
            try {
                ByteArrayOutputStream baos = new ByteArrayOutputStream();
                DataOutputStream out = new DataOutputStream(baos);
                out.writeInt(0xCAFEBABE);
                out.writeShort(0);
                out.writeShort(65); // Java 21
                out.writeShort(pool.size() + 1);
                for (byte[] entry : pool) {
                    if (entry != null) {
                        out.write(entry);
                    }
                }
                out.writeShort(ACC_PUBLIC | ACC_SUPER);
                out.writeShort(thisCls);
                out.writeShort(superCls);
                out.writeShort(0); // interfaces
                out.writeShort(fields.size());
                for (int[] f : fields) {
                    out.writeShort(f[0]);
                    out.writeShort(f[1]);
                    out.writeShort(f[2]);
                    out.writeShort(0);
                }
                out.writeShort(methods.size());
                for (MethodDef m : methods) {
                    out.writeShort(m.flags);
                    out.writeShort(m.nameIdx);
                    out.writeShort(m.descIdx);
                    out.writeShort(1); // Code attribute
                    out.writeShort(codeAttr);
                    out.writeInt(12 + m.code.length);
                    out.writeShort(m.maxStack);
                    out.writeShort(m.maxLocals);
                    out.writeInt(m.code.length);
                    out.write(m.code);
                    out.writeShort(0); // exception_table_length
                    out.writeShort(0); // attributes_count
                }
                out.writeShort(0); // class attributes
                out.flush();
                return baos.toByteArray();
            } catch (IOException e) {
                throw new AssertionError(e);
            }
        }
    }

    /** Isolated classloader hosting synthetic classes and resources without touching AppClassLoader. */
    private static final class FixtureClassLoader extends ClassLoader {
        private final Map<String, byte[]> classes;
        private final Map<String, byte[]> resources;
        private final boolean childFirst;

        FixtureClassLoader(
                ClassLoader parent,
                Map<String, byte[]> classes,
                Map<String, byte[]> resources,
                boolean childFirst) {
            super(parent);
            this.classes = classes;
            this.resources = resources;
            this.childFirst = childFirst;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (childFirst && classes.containsKey(name)) {
                synchronized (getClassLoadingLock(name)) {
                    Class<?> loaded = findLoadedClass(name);
                    if (loaded == null) {
                        loaded = findClass(name);
                    }
                    if (resolve) {
                        resolveClass(loaded);
                    }
                    return loaded;
                }
            }
            return super.loadClass(name, resolve);
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            byte[] bytes = classes.get(name);
            if (bytes == null) {
                throw new ClassNotFoundException(name);
            }
            return defineClass(name, bytes, 0, bytes.length);
        }

        @Override
        public InputStream getResourceAsStream(String name) {
            byte[] bytes = resources.get(name);
            if (bytes != null) {
                return new ByteArrayInputStream(bytes);
            }
            return super.getResourceAsStream(name);
        }
    }

    private static FixtureClassLoader customLoader(
            ClassLoader parent,
            String versionJson,
            Map<String, byte[]> customClasses,
            String... minimalInternalNames) {
        Map<String, byte[]> classes = new HashMap<>();
        for (String internal : minimalInternalNames) {
            classes.put(internal.replace('/', '.'), minimalClassBytes(internal));
        }
        for (Map.Entry<String, byte[]> e : customClasses.entrySet()) {
            classes.put(e.getKey().replace('/', '.'), e.getValue());
        }
        Map<String, byte[]> resources = new HashMap<>();
        if (versionJson != null) {
            resources.put("version.json", versionJson.getBytes(StandardCharsets.UTF_8));
        }
        return new FixtureClassLoader(parent, classes, resources, false);
    }

    private static FixtureClassLoader loaderWith(ClassLoader parent, String versionJson, String... internalClassNames) {
        return loaderWith(parent, versionJson, false, internalClassNames);
    }

    private static FixtureClassLoader loaderWith(
            ClassLoader parent,
            String versionJson,
            boolean childFirst,
            String... internalClassNames) {
        Map<String, byte[]> classes = new HashMap<>();
        for (String internal : internalClassNames) {
            classes.put(internal.replace('/', '.'), minimalClassBytes(internal));
        }
        Map<String, byte[]> resources = new HashMap<>();
        if (versionJson != null) {
            resources.put("version.json", versionJson.getBytes(StandardCharsets.UTF_8));
        }
        return new FixtureClassLoader(parent, classes, resources, childFirst);
    }

    private static Class<?> preload(ClassLoader loader, String internalName) {
        try {
            return Class.forName(internalName.replace('/', '.'), false, loader);
        } catch (ClassNotFoundException e) {
            throw new AssertionError("Failed to preload " + internalName, e);
        }
    }

    /** Legacy client class whose static no-argument `getter` returns a new instance of itself. */
    private static byte[] legacyClient(String internalName, String getter) {
        return new ClassFileBuilder(internalName)
                .returnNewObject(ClassFileBuilder.ACC_PUBLIC | ClassFileBuilder.ACC_STATIC,
                        getter, "()L" + internalName + ";", internalName)
                .build();
    }

    /** Legacy Forge: FML `Loader` with `MC_VERSION` on the boot loader, SRG client on the game loader. */
    private static ClassLoader legacyForge(ClassLoader app, String fmlLoader, String mcVersion) {
        ClassLoader boot = customLoader(app, null, Map.of(fmlLoader,
                new ClassFileBuilder(fmlLoader)
                        .field(ClassFileBuilder.ACC_PUBLIC | ClassFileBuilder.ACC_STATIC,
                                "MC_VERSION", "Ljava/lang/String;")
                        .build()));
        try {
            preload(boot, fmlLoader).getField("MC_VERSION").set(null, mcVersion);
        } catch (ReflectiveOperationException e) {
            throw new AssertionError(e);
        }
        ClassLoader game = loaderWith(boot, null,
                "net/minecraft/client/Minecraft", "net/minecraft/client/Session");
        preload(game, "net/minecraft/client/Minecraft");
        return game;
    }

    private static String versionJson(String id) {
        return "{\"id\":\"" + id + "\",\"name\":\"" + id + "\",\"stable\":true}";
    }

    private static void withActiveLoaders(ClassLoader[] loaders, Runnable body) {
        CountDownLatch ready = new CountDownLatch(loaders.length);
        CountDownLatch done = new CountDownLatch(1);
        Thread[] threads = new Thread[loaders.length];

        for (int i = 0; i < loaders.length; i++) {
            final ClassLoader cl = loaders[i];
            Thread t = new Thread(() -> {
                ready.countDown();
                try {
                    done.await();
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            }, i == 0 ? "Render thread" : "Fixture worker " + i);
            t.setDaemon(true);
            t.setContextClassLoader(cl);
            t.start();
            threads[i] = t;
        }

        try {
            ready.await();
            body.run();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new AssertionError(e);
        } finally {
            done.countDown();
            for (Thread t : threads) {
                try {
                    t.join(5000);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new AssertionError(e);
                }
                if (t.isAlive()) {
                    throw new AssertionError("Fixture thread failed to exit: " + t.getName());
                }
            }
        }
    }

    private static void assertSupported(
            String label,
            ClassLoader[] loaders,
            String expectedVersion,
            String expectedLauncher,
            String expectedLoader,
            String extraGameClass) {
        withActiveLoaders(loaders, () -> {
            if (!checkDetectedEnvironment(expectedVersion, expectedLauncher, expectedLoader, extraGameClass)) {
                throw new AssertionError("Expected supported environment failed: " + label);
            }
        });
    }

    private static void assertUnsupported(
            String label,
            ClassLoader[] loaders,
            boolean expectDetected,
            String expectedVersion,
            String expectedLauncher,
            String expectedLoader,
            String expectedReasonSubstr,
            String forbiddenReasonSubstr) {
        withActiveLoaders(loaders, () -> {
            if (!checkUnsupportedEnvironment(
                    expectDetected,
                    expectedVersion,
                    expectedLauncher,
                    expectedLoader,
                    expectedReasonSubstr,
                    forbiddenReasonSubstr)) {
                throw new AssertionError("Expected unsupported environment check failed: " + label);
            }
        });
    }

    public static void main(String[] args) throws Exception {
        if (Runtime.version().feature() != 21) {
            throw new AssertionError("This technical host requires Java 21");
        }
        System.load(args[0]);

        ClassLoader app = ClassLoader.getSystemClassLoader();

        // 0. Bare JVM (no Minecraft version.json) must fail with UnsupportedEnvironment.
        if (!checkUnsupportedEnvironment(false, "", "", "", "version.json", "")) {
            throw new AssertionError("Bare JVM must be rejected as UnsupportedEnvironment");
        }

        // 1. All 10 supported matrix configurations (plus 1.21.0 alias and delegating child CL).
        // 1.21 Standard Vanilla (isolated CL + child delegating CL to prove no false ambiguity)
        ClassLoader std121Vanilla = loaderWith(app, versionJson("1.21"), "fgo", "fhb");
        preload(std121Vanilla, "fgo");
        ClassLoader std121Child = loaderWith(std121Vanilla, null);
        assertSupported("1.21 standard none", new ClassLoader[]{std121Vanilla, std121Child},
                "1.21", "standard", "none", "fhb");

        // 1.21.0 alias -> canonical 1.21
        ClassLoader std1210Alias = loaderWith(app, versionJson("1.21.0"), "fgo", "fhb");
        preload(std1210Alias, "fgo");
        assertSupported("1.21.0 alias standard none", new ClassLoader[]{std1210Alias},
                "1.21", "standard", "none", "fhb");

        // 1.21 Standard Fabric (FabricLoader on parent/bootstrap CL, game classes on Knot-like child CL)
        ClassLoader fab121Boot = loaderWith(app, null, "net/fabricmc/loader/api/FabricLoader");
        ClassLoader fab121Game = loaderWith(fab121Boot, versionJson("1.21"),
                "net/minecraft/class_310", "net/minecraft/class_320");
        preload(fab121Game, "net/minecraft/class_310");
        assertSupported("1.21 standard fabric", new ClassLoader[]{fab121Game},
                "1.21", "standard", "fabric", "net/minecraft/class_320");

        // 1.21 Standard Forge (FMLLoader on parent/bootstrap CL, game classes on GAME child CL)
        ClassLoader forge121Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge121Game = loaderWith(forge121Boot, versionJson("1.21"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        preload(forge121Game, "net/minecraft/client/Minecraft");
        assertSupported("1.21 standard forge", new ClassLoader[]{forge121Game},
                "1.21", "standard", "forge", "net/minecraft/client/User");

        // 1.21 Standard Forge regression: Minecraft class also visible on system classloader
        // must NOT be loaded by Bridge::connect into AppClassLoader.
        Path outputRoot = Path.of(args[1]);
        Path shadowClass = outputRoot.resolve("net/minecraft/client/Minecraft.class");
        Files.createDirectories(shadowClass.getParent());
        try {
            Files.write(shadowClass, minimalClassBytes("net/minecraft/client/Minecraft"));
            if (app.getResource("net/minecraft/client/Minecraft.class") == null) {
                throw new AssertionError("Shadow Minecraft class must be visible on system classloader");
            }
            ClassLoader forgeShadowBoot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
            ClassLoader forgeShadowGame = loaderWith(forgeShadowBoot, versionJson("1.21"), true,
                    "net/minecraft/client/Minecraft", "net/minecraft/client/User");
            Class<?> preloadedClient = preload(forgeShadowGame, "net/minecraft/client/Minecraft");
            if (preloadedClient.getClassLoader() != forgeShadowGame) {
                throw new AssertionError("Expected child-first preload on forgeShadowGame");
            }
            assertSupported("1.21 standard forge with client visible on system CL",
                    new ClassLoader[]{forgeShadowGame},
                    "1.21", "standard", "forge", "net/minecraft/client/User");
        } finally {
            Files.deleteIfExists(shadowClass);
            for (Path dir = shadowClass.getParent();
                 dir != null && !dir.equals(outputRoot);
                 dir = dir.getParent()) {
                try {
                    Files.deleteIfExists(dir);
                } catch (IOException ignored) {
                    break;
                }
            }
        }
        try {
            Class.forName("net.minecraft.client.Minecraft", false, app);
            throw new AssertionError("Bridge::connect unexpectedly loaded Minecraft on system classloader");
        } catch (ClassNotFoundException expected) {
            // Expected: system classloader never loaded Minecraft.
        }

        // 1.21 Lunar (no loader): Genesis on parent CL, game classes on GenesisClassLoader child
        ClassLoader lunar121Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunar121Game = loaderWith(lunar121Boot, versionJson("1.21"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        preload(lunar121Game, "net/minecraft/client/Minecraft");
        assertSupported("1.21 lunar none", new ClassLoader[]{lunar121Game},
                "1.21", "lunar", "none", "net/minecraft/client/User");

        // 1.21 Lunar + Fabric: Genesis on parent CL, FabricLoader + game classes on game CL
        ClassLoader lunarFab121Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunarFab121Game = loaderWith(lunarFab121Boot, versionJson("1.21"),
                "net/fabricmc/loader/api/FabricLoader", "net/minecraft/class_310", "net/minecraft/class_320");
        preload(lunarFab121Game, "net/minecraft/class_310");
        assertSupported("1.21 lunar fabric", new ClassLoader[]{lunarFab121Game},
                "1.21", "lunar", "fabric", "net/minecraft/class_320");

        // 1.21.11 Standard Vanilla
        ClassLoader std12111Vanilla = loaderWith(app, versionJson("1.21.11"), "gfj", "gfu");
        preload(std12111Vanilla, "gfj");
        assertSupported("1.21.11 standard none", new ClassLoader[]{std12111Vanilla},
                "1.21.11", "standard", "none", "gfu");

        // 1.21.11 Standard Fabric
        ClassLoader fab12111Boot = loaderWith(app, null, "net/fabricmc/loader/api/FabricLoader");
        ClassLoader fab12111Game = loaderWith(fab12111Boot, versionJson("1.21.11"),
                "net/minecraft/class_310", "net/minecraft/class_320");
        preload(fab12111Game, "net/minecraft/class_310");
        assertSupported("1.21.11 standard fabric", new ClassLoader[]{fab12111Game},
                "1.21.11", "standard", "fabric", "net/minecraft/class_320");

        // 1.21.11 Standard Forge
        ClassLoader forge12111Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge12111Game = loaderWith(forge12111Boot, versionJson("1.21.11"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        preload(forge12111Game, "net/minecraft/client/Minecraft");
        assertSupported("1.21.11 standard forge", new ClassLoader[]{forge12111Game},
                "1.21.11", "standard", "forge", "net/minecraft/client/User");

        // 1.21.11 Lunar (no loader, detected via IchorAPI marker as well)
        ClassLoader lunar12111Boot = loaderWith(app, null, "com/moonsworth/lunar/ichor/api/IchorAPI");
        ClassLoader lunar12111Game = loaderWith(lunar12111Boot, versionJson("1.21.11"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        preload(lunar12111Game, "net/minecraft/client/Minecraft");
        assertSupported("1.21.11 lunar none", new ClassLoader[]{lunar12111Game},
                "1.21.11", "lunar", "none", "net/minecraft/client/User");

        // 1.21.11 Lunar + Fabric
        ClassLoader lunarFab12111Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunarFab12111Game = loaderWith(lunarFab12111Boot, versionJson("1.21.11"),
                "net/fabricmc/loader/api/FabricLoader", "net/minecraft/class_310", "net/minecraft/class_320");
        preload(lunarFab12111Game, "net/minecraft/class_310");
        assertSupported("1.21.11 lunar fabric", new ClassLoader[]{lunarFab12111Game},
                "1.21.11", "lunar", "fabric", "net/minecraft/class_320");

        // Legacy 1.7.10 to 1.8.9: no version.json. Vanilla and Lunar are identified by their
        // client class and its static getter; a loaded decoy with another version's client name
        // (1.7.10 "bao") but no matching getter must not count.
        ClassLoader std189Vanilla = customLoader(app, null,
                Map.of("ave", legacyClient("ave", "A")), "bao", "avm");
        preload(std189Vanilla, "ave");
        preload(std189Vanilla, "bao");
        assertSupported("1.8.9 standard none", new ClassLoader[]{std189Vanilla},
                "1.8.9", "standard", "none", "avm");

        ClassLoader lunar189Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunar189Game = customLoader(lunar189Boot, null,
                Map.of("net/minecraft/client/Minecraft",
                        legacyClient("net/minecraft/client/Minecraft", "getMinecraft")),
                "net/minecraft/client/Session");
        preload(lunar189Game, "net/minecraft/client/Minecraft");
        assertSupported("1.8.9 lunar none", new ClassLoader[]{lunar189Game},
                "1.8.9", "lunar", "none", "net/minecraft/client/Session");

        // Legacy Forge runs SRG names shared by 1.7.10 to 1.8.9: the version is FML Loader.MC_VERSION.
        assertSupported("1.8 standard forge", new ClassLoader[]{legacyForge(app,
                        "net/minecraftforge/fml/common/Loader", "1.8")},
                "1.8", "standard", "forge", "net/minecraft/client/Session");
        assertSupported("1.7.10 standard forge", new ClassLoader[]{legacyForge(app,
                        "cpw/mods/fml/common/Loader", "1.7.10")},
                "1.7.10", "standard", "forge", "net/minecraft/client/Session");

        // Fabric is not targeted before 1.21.
        ClassLoader fab189 = customLoader(app, null, Map.of("ave", legacyClient("ave", "A")),
                "net/fabricmc/loader/api/FabricLoader");
        preload(fab189, "ave");
        assertUnsupported("1.8.9 standard fabric", new ClassLoader[]{fab189},
                true, "1.8.9", "standard", "fabric", "mc-mappings", "");

        // 2. Unsupported & ambiguous environments must be rejected with clear diagnostics.
        // Lunar + Forge (1.21 & 1.21.11)
        assertUnsupported("1.21 lunar forge",
                new ClassLoader[]{loaderWith(app, versionJson("1.21"),
                        "com/moonsworth/lunar/genesis/Genesis",
                        "net/minecraftforge/fml/loading/FMLLoader",
                        "net/minecraft/client/Minecraft")},
                true, "1.21", "lunar", "forge", "mc-mappings", "");
        assertUnsupported("1.21.11 lunar forge",
                new ClassLoader[]{loaderWith(app, versionJson("1.21.11"),
                        "com/moonsworth/lunar/genesis/Genesis",
                        "net/minecraftforge/fml/loading/FMLLoader",
                        "net/minecraft/client/Minecraft")},
                true, "1.21.11", "lunar", "forge", "mc-mappings", "");

        // Unsupported Minecraft versions
        for (String badVersion : new String[]{"1.21.1", "1.21-pre1", "24w14a", "26.1"}) {
            assertUnsupported("unsupported version " + badVersion,
                    new ClassLoader[]{loaderWith(app, versionJson(badVersion), "net/minecraft/client/Minecraft")},
                    true, badVersion, "standard", "none", "mc-mappings", "");
        }

        // Malformed version.json
        assertUnsupported("malformed version.json",
                new ClassLoader[]{loaderWith(app, "{not-valid-json", "fgo")},
                false, "", "", "", "version.json", "");

        // Conflicting version.json across two threads
        assertUnsupported("conflicting versions",
                new ClassLoader[]{
                        loaderWith(app, versionJson("1.21"), "fgo"),
                        loaderWith(app, versionJson("1.21.11"), "gfj")
                },
                false, "", "", "", "ambiguous", "");

        // Ambiguous loader (both Fabric and Forge)
        assertUnsupported("ambiguous fabric + forge",
                new ClassLoader[]{loaderWith(app, versionJson("1.21"),
                        "net/fabricmc/loader/api/FabricLoader",
                        "net/minecraftforge/fml/loading/FMLLoader",
                        "net/minecraft/class_310")},
                false, "", "", "", "ambiguous", "");

        // Unsupported loaders: Quilt (even with Fabric compat) & NeoForge
        assertUnsupported("quilt with fabric compat",
                new ClassLoader[]{loaderWith(app, versionJson("1.21"),
                        "org/quiltmc/loader/api/QuiltLoader",
                        "net/fabricmc/loader/api/FabricLoader",
                        "net/minecraft/class_310")},
                false, "", "", "", "Quilt", "");
        assertUnsupported("neoforge",
                new ClassLoader[]{loaderWith(app, versionJson("1.21"),
                        "net/neoforged/fml/loading/FMLLoader",
                        "net/minecraft/client/Minecraft")},
                false, "", "", "", "NeoForge", "");

        // Proof failure: 1.21 Standard Vanilla expects obfuscated client class, not Mojang name;
        // diagnostic must mention minecraft.client and must NOT leak obfuscated "fgo".
        assertUnsupported("missing minecraft.client proof",
                new ClassLoader[]{loaderWith(app, versionJson("1.21"), "net/minecraft/client/Minecraft")},
                true, "1.21", "standard", "none", "minecraft.client", "fgo");

        // Ambiguous game classloader: two isolated loaders each defining distinct fgo classes
        ClassLoader ambigA = loaderWith(app, versionJson("1.21"), "fgo");
        ClassLoader ambigB = loaderWith(app, versionJson("1.21"), "fgo");
        preload(ambigA, "fgo");
        preload(ambigB, "fgo");
        assertUnsupported("ambiguous game classloader",
                new ClassLoader[]{ambigA, ambigB},
                true, "1.21", "standard", "none", "ambiguous game classloader", "fgo");

        // Unrelated loaders: version.json on one loader, minecraft.client on a separate loader
        ClassLoader splitA = loaderWith(app, versionJson("1.21"));
        ClassLoader splitB = loaderWith(app, null, "fgo");
        preload(splitB, "fgo");
        assertUnsupported("split version.json and client class",
                new ClassLoader[]{splitA, splitB},
                true, "1.21", "standard", "none", "version.json", "fgo");

        // 3. Session lifecycle, exception, busy disconnect, and cleanup checks
        // inside a valid fixture environment.
        ClassLoader lifecycleLoader = loaderWith(app, versionJson("1.21"), "fgo");
        preload(lifecycleLoader, "fgo");
        withActiveLoaders(new ClassLoader[]{lifecycleLoader}, () -> {
            if (!checkSessionLifecycle()) {
                throw new AssertionError("Session lifecycle check failed");
            }
            if (!checkJavaExceptionConversion()) {
                throw new AssertionError("Java exception conversion check failed");
            }
            if (!checkPartialInitCleanup()) {
                throw new AssertionError("Partial init cleanup check failed");
            }
            if (!checkBusyDisconnect()) {
                throw new AssertionError("Busy disconnect check failed");
            }
            if (!checkConnectionFailedCleanup()) {
                throw new AssertionError("ConnectionFailed cleanup check failed");
            }

            String original = System.getProperty("java.specification.version");
            try {
                System.setProperty("java.specification.version", "17");
                if (!checkRejectedConnect()) {
                    throw new AssertionError("Rejected connect check failed");
                }
            } finally {
                System.setProperty("java.specification.version", original);
            }

            // Explicit reconnect after a failed connect must succeed and leave the JVM alive.
            if (!checkSessionLifecycle()) {
                throw new AssertionError("Reconnect after failed connect did not succeed");
            }
        });

        // 4. Member resolution, signature checks, version-scoped symbols, version-specific
        // type conversions, and session / classloader cache isolation & invalidation.
        runMemberResolutionTests(app);
        var playerFixtures = java.nio.file.Path.of(args[1]).resolve("player");
        PlayerFixture.run(playerFixtures, "1.21");
        PlayerFixture.run(playerFixtures, "1.21.11");
        LegacyFixture.run(playerFixtures);

        System.out.println("mc-bridge Java 21 session, environment & member cache host passed; JVM remains alive");
    }

    private static void runMemberResolutionTests(ClassLoader app) {
        int PUB = ClassFileBuilder.ACC_PUBLIC;
        int PUB_STATIC = ClassFileBuilder.ACC_PUBLIC | ClassFileBuilder.ACC_STATIC;

        // 4a. 1.21 Standard Forge fixture with all 5 version-specific-type symbols, static
        // members, constructor, 1.21-scoped packet method, and throwing method.
        Map<String, byte[]> classes121 = new HashMap<>();
        classes121.put("net/minecraft/client/Minecraft",
                new ClassFileBuilder("net/minecraft/client/Minecraft")
                        .returnNewObject(PUB_STATIC, "getInstance", "()Lnet/minecraft/client/Minecraft;",
                                "net/minecraft/client/Minecraft")
                        .build());
        classes121.put("net/minecraft/world/entity/Entity",
                new ClassFileBuilder("net/minecraft/world/entity/Entity")
                        .field(PUB, "tickCount", "I")
                        .field(PUB, "fallDistance", "F")
                        .returnInt(PUB, "getId", "()I", 777)
                        .throwIllegalState(PUB, "isAlive", "()Z", "boom from cached method")
                        .build());
        classes121.put("net/minecraft/world/level/GameType",
                new ClassFileBuilder("net/minecraft/world/level/GameType")
                        .field(PUB_STATIC, "SURVIVAL", "Lnet/minecraft/world/level/GameType;")
                        .build());
        classes121.put("net/minecraft/world/phys/Vec3",
                new ClassFileBuilder("net/minecraft/world/phys/Vec3")
                        .field(PUB, "x", "D")
                        .field(PUB, "y", "D")
                        .field(PUB, "z", "D")
                        .vec3Ctor()
                        .build());
        classes121.put("net/minecraft/client/Camera",
                new ClassFileBuilder("net/minecraft/client/Camera").build());
        classes121.put("net/minecraft/client/renderer/GameRenderer",
                new ClassFileBuilder("net/minecraft/client/renderer/GameRenderer")
                        .returnDouble(PUB, "getFov", "(Lnet/minecraft/client/Camera;FZ)D", 72.5)
                        .build());
        classes121.put("net/minecraft/world/item/Item",
                new ClassFileBuilder("net/minecraft/world/item/Item").build());
        classes121.put("net/minecraft/world/item/ItemStack",
                new ClassFileBuilder("net/minecraft/world/item/ItemStack")
                        .returnNewObject(PUB, "getItem", "()Lnet/minecraft/world/item/Item;",
                                "net/minecraft/world/item/Item")
                        .build());
        classes121.put("net/minecraft/world/item/ItemCooldowns",
                new ClassFileBuilder("net/minecraft/world/item/ItemCooldowns")
                        .requireNonNullArg1AndReturnFloat(PUB, "getCooldownPercent",
                                "(Lnet/minecraft/world/item/Item;F)F", 0.75f)
                        .build());
        classes121.put("net/minecraft/network/protocol/game/ClientboundMoveEntityPacket",
                new ClassFileBuilder("net/minecraft/network/protocol/game/ClientboundMoveEntityPacket")
                        .returnByte(PUB, "getyRot", "()B", (byte) 64)
                        .returnByte(PUB, "getxRot", "()B", (byte) -64)
                        .build());
        classes121.put("net/minecraft/network/protocol/game/ClientboundSetEntityMotionPacket",
                new ClassFileBuilder("net/minecraft/network/protocol/game/ClientboundSetEntityMotionPacket")
                        .returnDouble(PUB, "getXa", "()D", 1.25)
                        .build());

        ClassLoader forge121Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge121Members = customLoader(forge121Boot, versionJson("1.21"), classes121);
        preload(forge121Members, "net/minecraft/client/Minecraft");
        withActiveLoaders(new ClassLoader[]{forge121Members}, () -> {
            if (!checkMemberResolution121()) {
                throw new AssertionError("1.21 member resolution & conversion check failed");
            }
        });

        // 4b. 1.21.11 Standard Forge fixture with 1.21.11 types and 1.21.11-only scoped symbols.
        Map<String, byte[]> classes12111 = new HashMap<>();
        classes12111.put("net/minecraft/client/Minecraft",
                new ClassFileBuilder("net/minecraft/client/Minecraft").build());
        classes12111.put("net/minecraft/world/entity/Entity",
                new ClassFileBuilder("net/minecraft/world/entity/Entity")
                        .field(PUB, "fallDistance", "D")
                        .build());
        classes12111.put("net/minecraft/client/Camera",
                new ClassFileBuilder("net/minecraft/client/Camera").build());
        classes12111.put("net/minecraft/client/renderer/GameRenderer",
                new ClassFileBuilder("net/minecraft/client/renderer/GameRenderer")
                        .returnFloat(PUB, "getFov", "(Lnet/minecraft/client/Camera;FZ)F", 85.25f)
                        .build());
        classes12111.put("net/minecraft/world/item/ItemStack",
                new ClassFileBuilder("net/minecraft/world/item/ItemStack").build());
        classes12111.put("net/minecraft/world/item/ItemCooldowns",
                new ClassFileBuilder("net/minecraft/world/item/ItemCooldowns")
                        .requireNonNullArg1AndReturnFloat(PUB, "getCooldownPercent",
                                "(Lnet/minecraft/world/item/ItemStack;F)F", 0.25f)
                        .build());
        classes12111.put("net/minecraft/network/protocol/game/ClientboundMoveEntityPacket",
                new ClassFileBuilder("net/minecraft/network/protocol/game/ClientboundMoveEntityPacket")
                        .returnFloat(PUB, "getYRot", "()F", 135.5f)
                        .returnFloat(PUB, "getXRot", "()F", -45.25f)
                        .build());
        classes12111.put("net/minecraft/world/entity/PositionMoveRotation",
                new ClassFileBuilder("net/minecraft/world/entity/PositionMoveRotation")
                        .returnFloat(PUB, "yRot", "()F", 42.5f)
                        .build());

        ClassLoader forge12111Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge12111Members = customLoader(forge12111Boot, versionJson("1.21.11"), classes12111);
        preload(forge12111Members, "net/minecraft/client/Minecraft");
        withActiveLoaders(new ClassLoader[]{forge12111Members}, () -> {
            if (!checkMemberResolution12111()) {
                throw new AssertionError("1.21.11 member resolution & conversion check failed");
            }
        });

        // 4c. Runtime signature mismatch fixture (wrong field type, wrong static flag, wrong method descriptor).
        Map<String, byte[]> mismatchClasses = new HashMap<>();
        mismatchClasses.put("net/minecraft/client/Minecraft",
                new ClassFileBuilder("net/minecraft/client/Minecraft").build());
        mismatchClasses.put("net/minecraft/world/entity/Entity",
                new ClassFileBuilder("net/minecraft/world/entity/Entity")
                        .field(PUB, "tickCount", "F")           // wrong type: float instead of int
                        .field(PUB_STATIC, "xo", "D")           // wrong static flag: static instead of instance
                        .returnFloat(PUB, "getId", "()F", 1.0f) // wrong return descriptor: ()F instead of ()I
                        .returnInt(PUB_STATIC, "isAlive", "()Z", 1) // wrong static flag
                        .build());

        ClassLoader mismatchBoot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader mismatchLoader = customLoader(mismatchBoot, versionJson("1.21"), mismatchClasses);
        preload(mismatchLoader, "net/minecraft/client/Minecraft");
        withActiveLoaders(new ClassLoader[]{mismatchLoader}, () -> {
            if (!checkSignatureMismatchAndAbsent()) {
                throw new AssertionError("Signature mismatch and absent symbol check failed");
            }
        });

        // 4d. Session switch and classloader switch / invalidation (two distinct isolated loaders).
        ClassLoader switchBoot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        Map<String, byte[]> classesA = new HashMap<>();
        classesA.put("net/minecraft/client/Minecraft",
                new ClassFileBuilder("net/minecraft/client/Minecraft").build());
        classesA.put("net/minecraft/world/entity/Entity",
                new ClassFileBuilder("net/minecraft/world/entity/Entity")
                        .returnInt(PUB, "getId", "()I", 101)
                        .build());
        ClassLoader loaderA = customLoader(switchBoot, versionJson("1.21"), classesA);
        preload(loaderA, "net/minecraft/client/Minecraft");

        Map<String, byte[]> classesB = new HashMap<>();
        classesB.put("net/minecraft/client/Minecraft",
                new ClassFileBuilder("net/minecraft/client/Minecraft").build());
        classesB.put("net/minecraft/world/entity/Entity",
                new ClassFileBuilder("net/minecraft/world/entity/Entity")
                        .returnInt(PUB, "getId", "()I", 202)
                        .build());
        ClassLoader loaderB = customLoader(switchBoot, versionJson("1.21"), classesB);
        preload(loaderB, "net/minecraft/client/Minecraft");

        // Session 1 on loaderA -> disconnect -> Session 2 on loaderB.
        withActiveLoaders(new ClassLoader[]{loaderA}, () -> {
            if (!checkSessionCacheOnActiveLoader(101)) {
                throw new AssertionError("Session 1 cache check on loaderA failed");
            }
        });
        withActiveLoaders(new ClassLoader[]{loaderB}, () -> {
            if (!checkSessionCacheOnActiveLoader(202)) {
                throw new AssertionError("Session 2 cache check on loaderB failed");
            }
        });
    }
}
