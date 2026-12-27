package svc.bridge;

import io.netty.buffer.*;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import net.minecraft.*;

/** Hands SVCraft, on this computer only, the same world Minecraft received. It speaks the normal protocol, so SVCraft joins it like a server.
 *  Nothing SVCraft sends back goes any further than here. */
final class Feed {
    static final int PORT = 25599;
    private static final long KEEP = 3_000_000_000L;
    private final BlockingQueue<byte[]> out = new LinkedBlockingQueue<>();
    private final ArrayDeque<Object[]> recent = new ArrayDeque<>();   // {time, bytes}: sent again after a snapshot, so no change in between is lost
    private volatile boolean live, wanted;
    private volatile long queued;
    private volatile Socket client;
    private volatile class_2678 login;                                // the packet that told Minecraft which world this is
    private volatile class_2724 respawn;
    private class_9127<class_2602> codec; private Object codecFor;
    private int failed;

    void start() {
        Thread t = new Thread(this::serve, "svbridge-feed"); t.setDaemon(true); t.start();
    }
    private void serve() {
        try (ServerSocket s = new ServerSocket(PORT, 1, InetAddress.getLoopbackAddress())) {
            while (true) {
                try (Socket c = s.accept()) {
                    c.setTcpNoDelay(true); out.clear(); queued = 0; client = c;
                    Thread sink = new Thread(() -> { try { c.getInputStream().skip(Long.MAX_VALUE); byte[] b = new byte[4096]; while (c.getInputStream().read(b) >= 0) { } } catch (IOException e) { } finally { try { c.close(); } catch (IOException e) { } } }, "svbridge-sink");
                    sink.setDaemon(true); sink.start();
                    wanted = true;
                    OutputStream o = new BufferedOutputStream(c.getOutputStream(), 1 << 16);
                    while (!c.isClosed()) {
                        byte[] b = out.poll(200, TimeUnit.MILLISECONDS);
                        if (b == null) { o.flush(); continue; }
                        queued -= b.length;
                        ByteBuf n = Unpooled.buffer(5); varint(n, b.length); o.write(n.array(), 0, n.readableBytes()); o.write(b);
                        if (out.isEmpty()) o.flush();
                    }
                } catch (IOException | InterruptedException e) { System.out.println("[svcraft] SVCraft left: " + e.getMessage()); }
                live = wanted = false; client = null;
            }
        } catch (IOException e) { System.err.println("[svcraft] port " + PORT + ": " + e); }
    }
    private void send(byte[] b) {
        out.add(b); queued += b.length;
        if (queued > 512L << 20) { System.err.println("[svcraft] SVCraft reads too slowly"); try { client.close(); } catch (Exception e) { } }
    }
    static void varint(ByteBuf b, int v) { while ((v & ~0x7f) != 0) { b.writeByte(v & 0x7f | 0x80); v >>>= 7; } b.writeByte(v); }
    private static void str(ByteBuf b, String s) { byte[] d = s.getBytes(StandardCharsets.UTF_8); varint(b, d.length); b.writeBytes(d); }
    private static byte[] bytes(ByteBuf b) { byte[] d = new byte[b.readableBytes()]; b.readBytes(d); b.release(); return d; }

    /** Every packet of the play phase as it arrives, on the network thread. */
    void packet(Object listener, class_2596<?> p) {
        if (!(listener instanceof class_634 h)) return;
        if (p instanceof class_2678 l) { login = l; respawn = null; }
        if (p instanceof class_2724 r) respawn = r;
        if (!live && !wanted) return;
        try {
            if (p instanceof class_8042 b) { for (class_2596<?> q : b.method_48324()) one(h, q); } else one(h, p);
        } catch (Throwable t) { if (failed++ < 5) System.err.println("[svcraft] " + p.getClass().getName() + ": " + t); }
    }
    private void one(class_634 h, class_2596<?> p) {
        byte[] b = encode(h, p); long now = System.nanoTime();
        synchronized (recent) {
            recent.add(new Object[]{now, b});
            while (now - (long) recent.peek()[0] > KEEP) recent.poll();
            if (live) send(b);
        }
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    private synchronized byte[] encode(class_634 h, class_2596<?> p) {
        if (codecFor != h) { codec = (class_9127<class_2602>) (class_9127) class_9095.field_48173.method_68874(class_9129.method_56350(h.method_29091())); codecFor = h; }
        ByteBuf b = Unpooled.buffer(256);
        ((class_9139) codec.comp_2236()).encode(b, p);
        return bytes(b);
    }

    /** End of a client tick: a new SVCraft gets everything Minecraft knows now. */
    void tick(class_310 mc) {
        if (!wanted || mc.field_1687 == null || mc.field_1724 == null || login == null) return;
        class_634 h = mc.field_1724.field_3944;
        List<byte[]> all = new ArrayList<>();
        ByteBuf b = Unpooled.buffer(); varint(b, 2); b.writeLong(0).writeLong(0); str(b, "SVCraft"); varint(b, 0); all.add(bytes(b));          // login finished
        all.add(registry(mc.field_1687.method_30349().method_30530(class_7924.field_41236), "minecraft:worldgen/biome", false));
        all.add(registry(mc.field_1687.method_30349().method_30530(class_7924.field_41241), "minecraft:dimension_type", true));
        all.add(new byte[]{3});                                                                                                            // finish configuration
        all.add(encode(h, login));
        if (respawn != null) all.add(encode(h, respawn));
        int cx = mc.field_1724.method_31476().field_9181, cz = mc.field_1724.method_31476().field_9180, n = 0;
        class_631 chunks = mc.field_1687.method_2935(); long t = System.nanoTime();
        for (int r = 0; r <= 33; r++) for (int x = -r; x <= r; x++) for (int z = -r; z <= r; z++) {
            if (Math.max(Math.abs(x), Math.abs(z)) != r) continue;
            class_2818 c = chunks.method_2857(cx + x, cz + z, class_2806.field_12803, false);
            if (c != null) { all.add(encode(h, new class_2672(c, chunks.method_12130(), null, null))); n++; }
        }
        synchronized (recent) {
            long now = System.nanoTime();
            for (byte[] p : all) send(p);
            for (Object[] p : recent) if (now - (long) p[0] < KEEP && !(((byte[]) p[1])[0] == 48)) send((byte[]) p[1]);   // 48 = login: that would start the world over
            wanted = false; live = true;
        }
        System.out.println("[svcraft] SVCraft joined: " + n + " chunks in " + (System.nanoTime() - t) / 1000000 + " ms");
    }
    private static byte[] registry(class_2378<?> r, String name, boolean heights) {
        ByteBuf b = Unpooled.buffer(); varint(b, 7); str(b, name); varint(b, r.method_10204());
        for (int i = 0; i < r.method_10204(); i++) {
            Object v = r.method_10200(i); str(b, id(r, v)); b.writeBoolean(heights);
            if (heights) { class_2874 d = (class_2874) v; b.writeByte(10); tag(b, "min_y", d.comp_651()); tag(b, "height", d.comp_652()); b.writeByte(0); }
        }
        return bytes(b);
    }
    @SuppressWarnings("unchecked") private static <T> String id(class_2378<T> r, Object v) { return r.method_10221((T) v).toString(); }
    private static void tag(ByteBuf b, String n, int v) { b.writeByte(3); b.writeShort(n.length()); b.writeBytes(n.getBytes(StandardCharsets.UTF_8)); b.writeInt(v); }
}
