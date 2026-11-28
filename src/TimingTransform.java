package jdk.internal.org.objectweb.asm.commons;

import jdk.internal.org.objectweb.asm.ClassReader;
import jdk.internal.org.objectweb.asm.ClassVisitor;
import jdk.internal.org.objectweb.asm.ClassWriter;
import jdk.internal.org.objectweb.asm.MethodVisitor;
import jdk.internal.org.objectweb.asm.Type;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

final class TimingTransform extends ClassVisitor {
    private final String owner, name, descriptor, levelName, levelDescriptor;
    private boolean found;

    private TimingTransform(ClassReader reader, ClassWriter writer, String name, String descriptor,
                            String levelName, String levelDescriptor) {
        super(ASM9, writer);
        this.owner = reader.getClassName();
        this.name = name;
        this.descriptor = descriptor;
        this.levelName = levelName;
        this.levelDescriptor = levelDescriptor;
    }

    static byte[] rewrite(byte[] bytes, String name, String descriptor, String levelName,
                          String levelDescriptor) {
        var reader = new ClassReader(bytes);
        var writer = new ClassWriter(reader, ClassWriter.COMPUTE_MAXS);
        var transformer = new TimingTransform(reader, writer, name, descriptor, levelName, levelDescriptor);
        reader.accept(transformer, ClassReader.EXPAND_FRAMES);
        if (!transformer.found) throw new IllegalArgumentException("Missing timing hook: " + name + descriptor);
        return writer.toByteArray();
    }

    @Override
    public MethodVisitor visitMethod(int access, String name, String desc, String signature, String[] exceptions) {
        var method = super.visitMethod(access, name, desc, signature, exceptions);
        if (!this.name.equals(name) || !descriptor.equals(desc)) return method;
        if ((access & (ACC_STATIC | ACC_ABSTRACT | ACC_NATIVE)) != 0) {
            throw new IllegalArgumentException("Timing hook needs an instance method with bytecode");
        }
        found = true;
        return new Exit(method, access, name, desc);
    }

    private final class Exit extends AdviceAdapter {
        private int worldFov;

        Exit(MethodVisitor method, int access, String name, String descriptor) {
            super(ASM9, method, access, name, descriptor);
        }

        @Override protected void onMethodEnter() {
            if (levelName == null) {
                worldFov = newLocal(Type.BOOLEAN_TYPE);
                loadArg(2);
                storeLocal(worldFov);
            }
        }

        @Override protected void onMethodExit(int opcode) {
            if (opcode == RETURN && levelName != null) {
                push(Type.getObjectType(owner));
                loadThis();
                mv.visitFieldInsn(GETFIELD, owner, levelName, levelDescriptor);
                mv.visitMethodInsn(INVOKESTATIC, "java/lang/McBridgeTiming", "onTick",
                        "(Ljava/lang/Class;Ljava/lang/Object;)V", false);
            } else if (levelName == null && (opcode == FRETURN || opcode == DRETURN)) {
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
    }
}
