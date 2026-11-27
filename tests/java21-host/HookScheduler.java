import java.lang.reflect.Modifier;
import java.util.Arrays;
import java.util.HashSet;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import java.util.stream.Stream;
import jdk.internal.org.objectweb.asm.ClassWriter;
import jdk.internal.org.objectweb.asm.Type;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

final class HookScheduler {
    private static final String PROBE = "HookProofEventLoop";

    static byte[] subclassBytes(Class<?> owner) {
        String parent = Type.getInternalName(owner);
        var writer = new ClassWriter(ClassWriter.COMPUTE_MAXS);
        writer.visit(V21, ACC_PUBLIC | ACC_FINAL | ACC_SUPER, PROBE, null, parent, null);
        writer.visitField(ACC_PRIVATE | ACC_FINAL, "thread", "Ljava/lang/Thread;", null, null).visitEnd();
        var ctor = writer.visitMethod(ACC_PUBLIC, "<init>", "(Ljava/lang/Thread;)V", null, null);
        ctor.visitCode();
        ctor.visitVarInsn(ALOAD, 0);
        ctor.visitLdcInsn(PROBE);
        ctor.visitMethodInsn(INVOKESPECIAL, parent, "<init>", "(Ljava/lang/String;)V", false);
        ctor.visitVarInsn(ALOAD, 0);
        ctor.visitVarInsn(ALOAD, 1);
        ctor.visitFieldInsn(PUTFIELD, PROBE, "thread", "Ljava/lang/Thread;");
        ctor.visitInsn(RETURN);
        ctor.visitMaxs(0, 0);
        ctor.visitEnd();
        var methods = Stream.concat(Arrays.stream(owner.getDeclaredMethods()), Arrays.stream(owner.getMethods()))
                .filter(method -> Modifier.isAbstract(method.getModifiers())).toList();
        var generated = new HashSet<String>();
        for (var abstractMethod : methods) {
            var descriptor = Type.getMethodDescriptor(abstractMethod);
            if (!generated.add(abstractMethod.getName() + descriptor)) continue;
            var method = writer.visitMethod(ACC_PUBLIC, abstractMethod.getName(), descriptor, null, null);
            method.visitCode();
            // Only the owner thread, task wrapping and readiness are supplied by the technical host.
            switch (descriptor) {
                case "()Ljava/lang/Thread;" -> {
                    method.visitVarInsn(ALOAD, 0);
                    method.visitFieldInsn(GETFIELD, PROBE, "thread", "Ljava/lang/Thread;");
                    method.visitInsn(ARETURN);
                }
                case "(Ljava/lang/Runnable;)Ljava/lang/Runnable;" -> {
                    method.visitVarInsn(ALOAD, 1);
                    method.visitInsn(ARETURN);
                }
                case "(Ljava/lang/Runnable;)Z" -> {
                    method.visitInsn(ICONST_1);
                    method.visitInsn(IRETURN);
                }
                default -> throw new IllegalStateException("Unexpected scheduler method: " + abstractMethod);
            }
            method.visitMaxs(0, 0);
            method.visitEnd();
        }
        writer.visitEnd();
        return writer.toByteArray();
    }

    static void verify(Class<?> owner, Class<?> probe, String sameName, String executeName) throws Exception {
        Thread gameThread = Thread.currentThread();
        Object scheduler = probe.getConstructor(Thread.class).newInstance(gameThread);
        var same = owner.getMethod(sameName);
        var execute = owner.getMethod(executeName, Runnable.class);
        // managedBlock is a test driver for the real queue. It is outside the bridge catalogue.
        var drains = Arrays.stream(owner.getDeclaredMethods())
                .filter(method -> Modifier.isPublic(method.getModifiers()) && method.getReturnType() == void.class
                        && Arrays.equals(method.getParameterTypes(), new Class<?>[] { BooleanSupplier.class }))
                .toList();
        HookHost.check(drains.size() == 1, "expected one scheduler drain on " + owner.getName());
        HookHost.check((boolean) same.invoke(scheduler), "artifact did not identify the owner thread");
        var queued = new FutureTask<>(() -> {
            HookHost.check((boolean) same.invoke(scheduler), "artifact dispatch ran off the owner thread");
            return Thread.currentThread();
        });
        var submit = new FutureTask<>(() -> {
            HookHost.check(!(boolean) same.invoke(scheduler), "artifact identified the submitter as the owner");
            execute.invoke(scheduler, queued);
            return null;
        });
        Thread.ofPlatform().daemon().start(submit);
        submit.get(5, TimeUnit.SECONDS);
        HookHost.check(!queued.isDone(), "artifact execute ran the task inline on the submitter");
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        BooleanSupplier finished = () -> queued.isDone() || System.nanoTime() - deadline >= 0;
        drains.getFirst().invoke(scheduler, finished);
        HookHost.check(queued.isDone() && queued.get() == gameThread, "artifact did not dispatch on the owner thread");
    }
}
