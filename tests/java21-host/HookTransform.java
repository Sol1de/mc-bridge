import java.lang.instrument.ClassFileTransformer;
import java.security.ProtectionDomain;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import jdk.internal.org.objectweb.asm.ClassReader;
import jdk.internal.org.objectweb.asm.ClassVisitor;
import jdk.internal.org.objectweb.asm.ClassWriter;
import jdk.internal.org.objectweb.asm.Label;
import jdk.internal.org.objectweb.asm.MethodVisitor;
import jdk.internal.org.objectweb.asm.Type;
import jdk.internal.org.objectweb.asm.commons.AdviceAdapter;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

final class HookTransform implements ClassFileTransformer {
    record Target(String event, String owner, String name, String descriptor) {
        boolean isHook() { return !event.equals("same") && !event.equals("execute"); }
    }

    private final Map<Class<?>, List<Target>> targets;
    private final int generation;
    private final Set<Target> installed = new HashSet<>();
    private RuntimeException failure;

    HookTransform(Map<Class<?>, List<Target>> targets, int generation) {
        this.targets = targets;
        this.generation = generation;
    }

    @Override
    public byte[] transform(Module module, ClassLoader loader, String name, Class<?> type,
                            ProtectionDomain domain, byte[] bytes) {
        var methods = targets.get(type);
        if (methods == null) return null;
        try {
            byte[] result = rewrite(bytes, methods, generation);
            installed.addAll(methods);
            return result;
        } catch (RuntimeException e) {
            // Instrumentation handles transformer exceptions as a no-op.
            failure = e;
            return null;
        }
    }

    void verifyInstalled() {
        if (failure != null) throw failure;
        if (installed.size() != targets.values().stream().mapToInt(List::size).sum()) {
            throw new IllegalStateException("Missing live transformation");
        }
    }

    static byte[] rewrite(byte[] bytes, List<Target> targets, int generation) {
        var reader = new ClassReader(bytes);
        var writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        var found = new HashSet<Target>();
        reader.accept(new ClassVisitor(ASM9, writer) {
            @Override
            public MethodVisitor visitMethod(int access, String name, String desc, String sig, String[] exceptions) {
                var next = super.visitMethod(access, name, desc, sig, exceptions);
                return targets.stream().filter(t -> t.owner().equals(reader.getClassName())
                        && t.name().equals(name) && t.descriptor().equals(desc)).findFirst().map(t -> {
                    if ((access & (ACC_STATIC | ACC_ABSTRACT | ACC_NATIVE)) != 0) {
                        throw new IllegalStateException("Expected an instance method with bytecode: " + t);
                    }
                    found.add(t);
                    if (t.event().equals("frame")) return frameHook(next, access, t, generation);
                    return t.isHook() ? hook(next, t, generation) : next;
                }).orElse(next);
            }
        }, ClassReader.EXPAND_FRAMES);
        if (found.size() != targets.size()) {
            var missing = new HashSet<>(targets);
            missing.removeAll(found);
            throw new IllegalStateException("Missing declared methods: " + missing);
        }
        return writer.toByteArray();
    }

    private static MethodVisitor frameHook(MethodVisitor next, int access, Target target, int generation) {
        return new AdviceAdapter(ASM9, next, access, target.name(), target.descriptor()) {
            private int partial;

            @Override protected void onMethodEnter() {
                // The real method can reuse the original argument's slot before a return.
                partial = newLocal(Type.FLOAT_TYPE);
                loadArg(0);
                storeLocal(partial);
            }

            @Override protected void onMethodExit(int opcode) {
                if (opcode != RETURN) return;
                push(generation);
                push("frame");
                loadLocal(partial);
                mv.visitMethodInsn(INVOKESTATIC, "HookHost", "observe", "(ILjava/lang/String;F)V", false);
            }
        };
    }

    private static MethodVisitor hook(MethodVisitor next, Target target, int generation) {
        var event = target.event();
        return new MethodVisitor(ASM9, next) {
            @Override
            public void visitCode() {
                super.visitCode();
                switch (event) {
                    case "tick" -> { }
                    case "pre" -> observe();
                    default -> {
                        var packet = Type.getArgumentTypes(target.descriptor())[0].getInternalName();
                        var proceed = new Label();
                        mv.visitLdcInsn(generation);
                        mv.visitLdcInsn(event);
                        mv.visitVarInsn(ALOAD, 0);
                        mv.visitVarInsn(ALOAD, 1);
                        mv.visitMethodInsn(INVOKESTATIC, "HookHost", "intercept",
                                "(ILjava/lang/String;Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;", false);
                        mv.visitInsn(DUP);
                        mv.visitJumpInsn(IFNONNULL, proceed);
                        mv.visitInsn(POP);
                        mv.visitInsn(RETURN);
                        mv.visitLabel(proceed);
                        mv.visitFrame(F_NEW, 2, new Object[] { target.owner(), packet },
                                1, new Object[] { "java/lang/Object" });
                        mv.visitTypeInsn(CHECKCAST, packet);
                        mv.visitVarInsn(ASTORE, 1);
                    }
                }
            }

            @Override
            public void visitInsn(int opcode) {
                if (opcode == RETURN && event.equals("tick")) observe();
                super.visitInsn(opcode);
            }

            private void observe() {
                mv.visitLdcInsn(generation);
                mv.visitLdcInsn(event);
                mv.visitInsn(FCONST_0);
                mv.visitMethodInsn(INVOKESTATIC, "HookHost", "observe", "(ILjava/lang/String;F)V", false);
            }
        };
    }
}
