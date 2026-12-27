package svc.bridge;

import java.lang.invoke.VarHandle;
import java.nio.*;
import java.nio.channels.FileChannel;
import java.nio.file.*;

/** The 8 KB both programs see. Layout = crates/app/src/bridge.rs. Little endian. */
final class Shared {
    static final int MAGIC = 0x31425653, GEN = 4, W = 8, H = 12, SIZE = 16, DSIZE = 24, FB_W = 48, FB_H = 52, SEQ = 64, SLOT = 128, TICK = 320, EYE = 328, YAW = 376, PITCH = 380, FLAGS = 384,
        BEAT = 1024, LOOK_YAW = 1028, LOOK_PITCH = 1032, LOOK_ON = 1036, HEAD = 1040, WANT_W = 1044, WANT_H = 1048, LIT = 1052, RING = 2048, RINGS = 128, LIGHT = 4096, AIR = 5120;
    final MappedByteBuffer m;
    private int beat, tail; private long alive;

    Shared(Path p) throws java.io.IOException {
        Files.createDirectories(p.getParent());
        try (FileChannel c = FileChannel.open(p, StandardOpenOption.READ, StandardOpenOption.WRITE, StandardOpenOption.CREATE)) { m = c.map(FileChannel.MapMode.READ_WRITE, 0, 8192); }
        m.order(ByteOrder.LITTLE_ENDIAN);
        m.putInt(0, MAGIC); m.putInt(LIT, 0); beat = m.getInt(BEAT); tail = m.getInt(HEAD);
    }
    /** SVCraft counts up while it runs; a second without that and this is an ordinary Minecraft again. */
    boolean active() {
        long now = System.nanoTime(); int b = m.getInt(BEAT);
        if (b != beat) { beat = b; alive = now; }
        return alive != 0 && now - alive < 1_000_000_000L;
    }
    void done() { VarHandle.releaseFence(); }
    interface Events { void on(int type, int a, int b, int c); }
    void events(Events e) {
        int head = m.getInt(HEAD); VarHandle.acquireFence();
        if (head - tail > RINGS || head - tail < 0) tail = head - Math.min(RINGS, Math.max(0, head));
        for (; tail != head; tail++) { int at = RING + Math.floorMod(tail, RINGS) * 16; e.on(m.getInt(at), m.getInt(at + 4), m.getInt(at + 8), m.getInt(at + 12)); }
    }
}
