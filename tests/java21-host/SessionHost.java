import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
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

    /** Isolated classloader hosting synthetic classes and resources without touching AppClassLoader. */
    private static final class FixtureClassLoader extends ClassLoader {
        private final Map<String, byte[]> classes;
        private final Map<String, byte[]> resources;

        FixtureClassLoader(ClassLoader parent, Map<String, byte[]> classes, Map<String, byte[]> resources) {
            super(parent);
            this.classes = classes;
            this.resources = resources;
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

    private static FixtureClassLoader loaderWith(ClassLoader parent, String versionJson, String... internalClassNames) {
        Map<String, byte[]> classes = new HashMap<>();
        for (String internal : internalClassNames) {
            classes.put(internal.replace('/', '.'), minimalClassBytes(internal));
        }
        Map<String, byte[]> resources = new HashMap<>();
        if (versionJson != null) {
            resources.put("version.json", versionJson.getBytes(StandardCharsets.UTF_8));
        }
        return new FixtureClassLoader(parent, classes, resources);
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

    public static void main(String[] args) {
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
        ClassLoader std121Child = loaderWith(std121Vanilla, null);
        assertSupported("1.21 standard none", new ClassLoader[]{std121Vanilla, std121Child},
                "1.21", "standard", "none", "fhb");

        // 1.21.0 alias -> canonical 1.21
        ClassLoader std1210Alias = loaderWith(app, versionJson("1.21.0"), "fgo", "fhb");
        assertSupported("1.21.0 alias standard none", new ClassLoader[]{std1210Alias},
                "1.21", "standard", "none", "fhb");

        // 1.21 Standard Fabric (FabricLoader on parent/bootstrap CL, game classes on Knot-like child CL)
        ClassLoader fab121Boot = loaderWith(app, null, "net/fabricmc/loader/api/FabricLoader");
        ClassLoader fab121Game = loaderWith(fab121Boot, versionJson("1.21"),
                "net/minecraft/class_310", "net/minecraft/class_320");
        assertSupported("1.21 standard fabric", new ClassLoader[]{fab121Game},
                "1.21", "standard", "fabric", "net/minecraft/class_320");

        // 1.21 Standard Forge (FMLLoader on parent/bootstrap CL, game classes on GAME child CL)
        ClassLoader forge121Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge121Game = loaderWith(forge121Boot, versionJson("1.21"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        assertSupported("1.21 standard forge", new ClassLoader[]{forge121Game},
                "1.21", "standard", "forge", "net/minecraft/client/User");

        // 1.21 Lunar (no loader): Genesis on parent CL, game classes on GenesisClassLoader child
        ClassLoader lunar121Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunar121Game = loaderWith(lunar121Boot, versionJson("1.21"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        assertSupported("1.21 lunar none", new ClassLoader[]{lunar121Game},
                "1.21", "lunar", "none", "net/minecraft/client/User");

        // 1.21 Lunar + Fabric: Genesis on parent CL, FabricLoader + game classes on game CL
        ClassLoader lunarFab121Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunarFab121Game = loaderWith(lunarFab121Boot, versionJson("1.21"),
                "net/fabricmc/loader/api/FabricLoader", "net/minecraft/class_310", "net/minecraft/class_320");
        assertSupported("1.21 lunar fabric", new ClassLoader[]{lunarFab121Game},
                "1.21", "lunar", "fabric", "net/minecraft/class_320");

        // 1.21.11 Standard Vanilla
        ClassLoader std12111Vanilla = loaderWith(app, versionJson("1.21.11"), "gfj", "gfu");
        assertSupported("1.21.11 standard none", new ClassLoader[]{std12111Vanilla},
                "1.21.11", "standard", "none", "gfu");

        // 1.21.11 Standard Fabric
        ClassLoader fab12111Boot = loaderWith(app, null, "net/fabricmc/loader/api/FabricLoader");
        ClassLoader fab12111Game = loaderWith(fab12111Boot, versionJson("1.21.11"),
                "net/minecraft/class_310", "net/minecraft/class_320");
        assertSupported("1.21.11 standard fabric", new ClassLoader[]{fab12111Game},
                "1.21.11", "standard", "fabric", "net/minecraft/class_320");

        // 1.21.11 Standard Forge
        ClassLoader forge12111Boot = loaderWith(app, null, "net/minecraftforge/fml/loading/FMLLoader");
        ClassLoader forge12111Game = loaderWith(forge12111Boot, versionJson("1.21.11"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        assertSupported("1.21.11 standard forge", new ClassLoader[]{forge12111Game},
                "1.21.11", "standard", "forge", "net/minecraft/client/User");

        // 1.21.11 Lunar (no loader, detected via IchorAPI marker as well)
        ClassLoader lunar12111Boot = loaderWith(app, null, "com/moonsworth/lunar/ichor/api/IchorAPI");
        ClassLoader lunar12111Game = loaderWith(lunar12111Boot, versionJson("1.21.11"),
                "net/minecraft/client/Minecraft", "net/minecraft/client/User");
        assertSupported("1.21.11 lunar none", new ClassLoader[]{lunar12111Game},
                "1.21.11", "lunar", "none", "net/minecraft/client/User");

        // 1.21.11 Lunar + Fabric
        ClassLoader lunarFab12111Boot = loaderWith(app, null, "com/moonsworth/lunar/genesis/Genesis");
        ClassLoader lunarFab12111Game = loaderWith(lunarFab12111Boot, versionJson("1.21.11"),
                "net/fabricmc/loader/api/FabricLoader", "net/minecraft/class_310", "net/minecraft/class_320");
        assertSupported("1.21.11 lunar fabric", new ClassLoader[]{lunarFab12111Game},
                "1.21.11", "lunar", "fabric", "net/minecraft/class_320");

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
        assertUnsupported("ambiguous game classloader",
                new ClassLoader[]{
                        loaderWith(app, versionJson("1.21"), "fgo"),
                        loaderWith(app, versionJson("1.21"), "fgo")
                },
                true, "1.21", "standard", "none", "ambiguous game classloader", "fgo");

        // Unrelated loaders: version.json on one loader, minecraft.client on a separate loader
        assertUnsupported("split version.json and client class",
                new ClassLoader[]{
                        loaderWith(app, versionJson("1.21")),
                        loaderWith(app, null, "fgo")
                },
                true, "1.21", "standard", "none", "version.json", "fgo");

        // 3. Existing MB-2 session lifecycle, exception, busy disconnect, and cleanup checks
        // inside a valid fixture environment.
        ClassLoader lifecycleLoader = loaderWith(app, versionJson("1.21"), "fgo");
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

        System.out.println("mc-bridge Java 21 session & environment host passed; JVM remains alive");
    }
}
