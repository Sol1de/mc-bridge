public final class SessionHost {
    private static native boolean checkSessionLifecycle();
    private static native boolean checkRejectedConnect();
    private static native boolean checkConnectionFailedCleanup();
    private static native boolean checkJavaExceptionConversion();
    private static native boolean checkPartialInitCleanup();
    private static native boolean checkBusyDisconnect();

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

    public static void main(String[] args) {
        if (Runtime.version().feature() != 21) {
            throw new AssertionError("This technical host requires Java 21");
        }
        System.load(args[0]);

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

        System.out.println("mc-bridge Java 21 session host passed; JVM remains alive");
    }
}
