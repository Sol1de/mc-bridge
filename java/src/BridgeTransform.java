package jdk.internal.org.objectweb.asm.commons;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import jdk.internal.org.objectweb.asm.ClassReader;
import jdk.internal.org.objectweb.asm.ClassVisitor;
import jdk.internal.org.objectweb.asm.ClassWriter;
import jdk.internal.org.objectweb.asm.Label;
import jdk.internal.org.objectweb.asm.MethodVisitor;
import jdk.internal.org.objectweb.asm.Type;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

final class BridgeTransform extends ClassVisitor {
    // Set by mc-bridge when it defines this class; detects a stale class from an earlier build.
    static String build;
    static final int TIMING_TICK = 0;
    static final int TIMING_FOV = 1;
    static final int OBSERVE_ENTER = 2;
    static final int OBSERVE_EXIT = 3;
    static final int OBSERVE_FRAME = 4;
    static final int INTERCEPT = 5;
    static final int TICK_GUARD = 6;

    private record Spec(int kind, String name, String descriptor, long generation,
                        int hookKind, String extra1, String extra2) {
        static Spec parse(String raw) {
            var parts = raw.split("\n", -1);
            if (parts.length != 6) throw new IllegalArgumentException("Invalid hook spec");
            return new Spec(
                    Integer.parseInt(parts[0]),
                    parts[1],
                    parts[2],
                    Long.parseLong(parts[3]),
                    parts[4].isEmpty() || !isInt(parts[4]) ? 0 : Integer.parseInt(parts[4]),
                    parts[4],
                    parts[5]);
        }

        private static boolean isInt(String value) {
            try {
                Integer.parseInt(value);
                return true;
            } catch (NumberFormatException ignored) {
                return false;
            }
        }
    }

    private final String owner;
    private final List<Spec> specs;
    private final HashSet<Spec> matched = new HashSet<>();

    private BridgeTransform(ClassReader reader, ClassWriter writer, List<Spec> specs) {
        super(ASM9, writer);
        this.owner = reader.getClassName();
        this.specs = specs;
    }

    static byte[] rewrite(byte[] bytes, String[] rawSpecs) {
        var specs = new ArrayList<Spec>(rawSpecs.length);
        for (var raw : rawSpecs) specs.add(Spec.parse(raw));
        var reader = new ClassReader(bytes);
        var writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        var transformer = new BridgeTransform(reader, writer, specs);
        reader.accept(transformer, ClassReader.EXPAND_FRAMES);
        if (transformer.matched.size() != specs.size()) {
            throw new IllegalArgumentException("Missing hook target in " + reader.getClassName());
        }
        return writer.toByteArray();
    }

    @Override
    public MethodVisitor visitMethod(int access, String name, String desc, String signature, String[] exceptions) {
        var method = super.visitMethod(access, name, desc, signature, exceptions);
        var active = new ArrayList<Spec>();
        for (var spec : specs) {
            if (spec.name.equals(name) && spec.descriptor.equals(desc)) active.add(spec);
        }
        if (active.isEmpty()) return method;
        if ((access & (ACC_STATIC | ACC_ABSTRACT | ACC_NATIVE)) != 0) {
            throw new IllegalArgumentException("Hook needs an instance method with bytecode: " + name + desc);
        }
        matched.addAll(active);
        return new HookAdvice(method, access, name, desc, active);
    }

    private final class HookAdvice extends AdviceAdapter {
        private final List<Spec> active;
        private final String methodDescriptor;
        private int worldFov = -1;
        private int partialTick = -1;
        private Label tickTryStart;

        HookAdvice(MethodVisitor method, int access, String name, String descriptor, List<Spec> active) {
            super(ASM9, method, access, name, descriptor);
            this.active = active;
            this.methodDescriptor = descriptor;
        }

        @Override protected void onMethodEnter() {
            for (var spec : active) {
                switch (spec.kind) {
                    case TIMING_FOV -> {
                        worldFov = newLocal(Type.BOOLEAN_TYPE);
                        loadArg(2);
                        storeLocal(worldFov);
                    }
                    case OBSERVE_FRAME -> {
                        // Minecraft 1.21 can reuse slot 1 before return, which fails verification.
                        if (partialTick < 0) {
                            partialTick = newLocal(Type.FLOAT_TYPE);
                            loadArg(0);
                            storeLocal(partialTick);
                        }
                    }
                    case OBSERVE_ENTER -> callObserve(spec.generation, spec.hookKind, -1);
                    case TICK_GUARD -> {
                        if (tickTryStart == null) {
                            mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeHooks", "enterTick", "()V", false);
                            tickTryStart = new Label();
                            mv.visitLabel(tickTryStart);
                        }
                    }
                    case INTERCEPT -> {
                        var packet = Type.getArgumentTypes(methodDescriptor)[0].getInternalName();
                        var proceed = new Label();
                        push(spec.generation);
                        push(spec.hookKind);
                        mv.visitVarInsn(ALOAD, 0);
                        mv.visitVarInsn(ALOAD, 1);
                        mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeHooks", "intercept",
                                "(JILjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;", false);
                        mv.visitInsn(DUP);
                        mv.visitJumpInsn(IFNONNULL, proceed);
                        mv.visitInsn(POP);
                        mv.visitInsn(RETURN);
                        mv.visitLabel(proceed);
                        mv.visitFrame(F_NEW, 2, new Object[] { owner, packet },
                                1, new Object[] { "java/lang/Object" });
                        mv.visitTypeInsn(CHECKCAST, packet);
                        mv.visitVarInsn(ASTORE, 1);
                    }
                    default -> { }
                }
            }
        }

        @Override protected void onMethodExit(int opcode) {
            if (opcode == RETURN && tickTryStart != null) {
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeHooks", "exitTick", "()V", false);
            }
            for (var spec : active) {
                switch (spec.kind) {
                    case TIMING_TICK -> {
                        if (opcode == RETURN) {
                            push(Type.getObjectType(owner));
                            loadThis();
                            mv.visitFieldInsn(GETFIELD, owner, spec.extra1, spec.extra2);
                            mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeTiming", "onTick",
                                    "(Ljava/lang/Class;Ljava/lang/Object;)V", false);
                        }
                    }
                    case TIMING_FOV -> {
                        if (opcode == FRETURN || opcode == DRETURN) {
                            if (opcode == FRETURN) dup();
                            else {
                                dup2();
                                cast(Type.DOUBLE_TYPE, Type.FLOAT_TYPE);
                            }
                            push(Type.getObjectType(owner));
                            loadLocal(worldFov);
                            mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeTiming", "recordFov",
                                    "(FLjava/lang/Class;Z)V", false);
                        }
                    }
                    case OBSERVE_EXIT -> {
                        if (opcode == RETURN) callObserve(spec.generation, spec.hookKind, -1);
                    }
                    case OBSERVE_FRAME -> {
                        if (opcode == RETURN) callObserve(spec.generation, spec.hookKind, partialTick);
                    }
                    default -> { }
                }
            }
        }

        @Override public void visitMaxs(int maxStack, int maxLocals) {
            if (tickTryStart != null) {
                var tickTryEnd = new Label();
                var tickCatch = new Label();
                mv.visitLabel(tickTryEnd);
                mv.visitTryCatchBlock(tickTryStart, tickTryEnd, tickCatch, null);
                mv.visitLabel(tickCatch);
                mv.visitFrame(F_NEW, 0, new Object[0], 1, new Object[] { "java/lang/Throwable" });
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeHooks", "exitTick", "()V", false);
                mv.visitInsn(ATHROW);
            }
            super.visitMaxs(maxStack, maxLocals);
        }

        private void callObserve(long generation, int observeKind, int partialLocal) {
            push(generation);
            push(observeKind);
            if (partialLocal >= 0) loadLocal(partialLocal);
            else mv.visitInsn(FCONST_0);
            mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeHooks", "observe", "(JIF)V", false);
        }
    }
}
