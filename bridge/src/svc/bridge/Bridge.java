package svc.bridge;

import com.mojang.blaze3d.systems.RenderSystem;
import java.nio.file.Path;
import net.fabricmc.api.ClientModInitializer;
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents;
import net.minecraft.*;
import org.lwjgl.glfw.GLFW;
import svc.bridge.mixin.*;

/** Minecraft without its terrain and sky: SVCraft draws those, this hands over the rest of the picture (mobs, chests, particles, other mods' drawing, hand, HUD, menus)
 *  as see-through layers, and the world data. Mouse and keys come back from SVCraft's window. Without SVCraft running it does nothing. */
public final class Bridge implements ClientModInitializer {
    static Shared shared; static final Feed feed = new Feed(); private static final Layers layers = new Layers();
    /** keeps the world in the picture, to compare both renderers */
    private static final boolean KEEP_WORLD = Boolean.getBoolean("svcraft.world");
    private static boolean on, inWorld, sharing, drawing, hand; private static float pa, pb; private static int seq, ticks; private static class_243 eye;
    private static float yaw, pitch, fov; private static class_243 at = class_243.field_1353;
    private static int askW, askH, lit, skyColor, fogColor; private static boolean outside; private static final float[] fog = new float[6];

    /** Minecraft's fog as it goes to the card: around the eye from, to; over the ground from, to; sky; clouds. */
    public static void fog(org.joml.Vector4f c, float... f) { if (c.w <= 0) return; fogColor = rgba(c.x) | rgba(c.y) << 8 | rgba(c.z) << 16 | rgba(c.w) << 24; System.arraycopy(f, 0, fog, 0, 6); }
    private static int rgba(float v) { return Math.round(Math.clamp(v, 0f, 1f) * 255); }
    public static void sky(int argb) { skyColor = argb >> 16 & 255 | argb & 0xff00 | (argb & 255) << 16; }

    @Override public void onInitializeClient() {
        Start.register();
        if (Start.unsupported() != null) return;
        try { shared = new Shared(Path.of(System.getProperty("svcraft.folder", Start.folder().toString())).resolve("bridge.bin")); }
        catch (Exception e) { System.err.println("[svcraft] off: " + e); return; }
        seq = shared.m.getInt(Shared.SEQ);
        feed.start();
        ClientTickEvents.END_CLIENT_TICK.register(Bridge::tick);
        System.out.println("[svcraft] ready");
    }
    public static boolean on() { return on; }
    public static boolean skipWorld() { return on && !KEEP_WORLD; }
    public static void packet(Object listener, class_2596<?> p) { if (shared != null) feed.packet(listener, p); }

    private static void tick(class_310 mc) {
        Start.tick(mc); feed.tick(mc);
        var m = shared.m; boolean w = mc.field_1724 != null && mc.field_1687 != null;
        m.putInt(Shared.FLAGS, (w ? 1 : 0) | (mc.field_1755 != null ? 2 : 0));
        if (!w) { eye = null; return; }
        class_243 now = mc.field_1724.method_33571(); if (eye == null || eye.method_1022(now) > 20) eye = now;
        m.putInt(Shared.TICK, ++ticks * 2 - 1); shared.done();       // odd: being written
        put(Shared.EYE, eye); put(Shared.EYE + 24, now);
        m.putFloat(Shared.YAW, mc.field_1724.method_36454()); m.putFloat(Shared.PITCH, mc.field_1724.method_36455());
        shared.done(); m.putInt(Shared.TICK, ticks * 2);
        eye = now;
    }
    private static void put(int at, class_243 v) { shared.m.putDouble(at, v.field_1352); shared.m.putDouble(at + 8, v.field_1351); shared.m.putDouble(at + 16, v.field_1350); }

    /** Before a frame: take over mouse and keys, look where SVCraft looks. */
    public static void frame() {
        if (shared == null) return;
        class_310 mc = class_310.method_1551(); class_276 t = mc.method_1522();
        shared.m.putInt(Shared.FB_W, t.field_1482); shared.m.putInt(Shared.FB_H, t.field_1481);
        on = shared.active(); inWorld = drawing = hand = false; if (!on) { sharing = false; return; }
        sharing = layers.ready(shared) && layers.w == t.field_1482 && layers.h == t.field_1481;
        long win = mc.method_22683().method_4490();
        // SVCraft's picture size: the window follows it, so the layers fit without stretching and both use the same aspect
        int ww = shared.m.getInt(Shared.WANT_W), wh = shared.m.getInt(Shared.WANT_H);
        if (ww > 0 && wh > 0 && ww <= 16384 && wh <= 16384 && (ww != t.field_1482 || wh != t.field_1481) && (ww != askW || wh != askH)) {
            askW = ww; askH = wh;
            int[] a = new int[1], b = new int[1], fw = new int[1], fh = new int[1];
            GLFW.glfwGetWindowSize(win, a, b); GLFW.glfwGetFramebufferSize(win, fw, fh);
            double sx = fw[0] > 0 ? (double) a[0] / fw[0] : 1, sy = fh[0] > 0 ? (double) b[0] / fh[0] : 1;
            GLFW.glfwSetWindowSize(win, (int) Math.round(ww * sx), (int) Math.round(wh * sy));
            System.out.println("[svcraft] window made " + ww + "x" + wh + " to fit SVCraft");
        }
        shared.events((type, a, b, c) -> {
            switch (type) {
                case 1 -> ((KeyboardIn) mc.field_1774).svb$key(win, b, new class_11908(a, 0, c));
                case 2 -> ((KeyboardIn) mc.field_1774).svb$char(win, new class_11905(a, c));
                case 3 -> ((MouseIn) mc.field_1729).svb$button(win, new class_11910(a, c), b);
                case 4 -> ((MouseIn) mc.field_1729).svb$move(win, Float.intBitsToFloat(a) * mc.method_22683().method_4480(), Float.intBitsToFloat(b) * mc.method_22683().method_4507());
                case 5 -> ((MouseIn) mc.field_1729).svb$scroll(win, 0, Float.intBitsToFloat(a));
                default -> { }
            }
        });
        if (mc.field_1724 != null && mc.field_1755 == null && shared.m.getInt(Shared.LOOK_ON) != 0) {
            float y = shared.m.getFloat(Shared.LOOK_YAW), p = shared.m.getFloat(Shared.LOOK_PITCH), old = mc.field_1724.method_36454();
            y = old + class_3532.method_15393(y - old);                  // the short way round
            mc.field_1724.method_36456(y); mc.field_1724.method_36457(p); mc.field_1724.field_5982 = y; mc.field_1724.field_6004 = p;
        }
    }
    public static void worldStart() { if (skipWorld()) clear(); }
    /** While Minecraft draws what stands in the world: all of it leaves its distance behind, so SVCraft can hide what is behind its walls. */
    public static boolean drawing() { return drawing; }
    /** The darker edges of the screen are multiplied in, which would also wipe out how solid the hand is. */
    public static boolean keepsAlpha(class_2960 pipeline) { return on && !drawing && pipeline.method_12832().contains("vignette"); }
    /** Bobbing would move the mobs against the ground, SVCraft's camera does not bob. The hand still does. */
    public static boolean steady() { return skipWorld() && !hand; }
    public static void levelStart(org.joml.Matrix4f projection) { drawing = skipWorld(); pa = projection.m22(); pb = projection.m32(); }
    public static void levelDone() {
        if (drawing && sharing) layers.distances(((class_10868) class_310.method_1551().method_1522().method_30278()).method_68427(), next(), pa, pb);
        drawing = false;
    }
    /** Everything mods drew into the world is there, hand and HUD are not. */
    public static void worldDone(class_757 r, float delta) {
        hand = true;
        if (!on || !sharing) return;
        class_4184 c = r.method_19418(); at = c.method_71156(); yaw = c.method_19330(); pitch = c.method_19329(); fov = ((Fov) r).svb$fov(c, delta, true); inWorld = true;
        class_310 mc = class_310.method_1551(); outside = c.method_19333() || mc.method_1560() != mc.field_1724;
        if (lit != ticks) { lit = ticks; layers.light(((class_10868) r.method_22974().method_71650().texture()).method_68427(), shared); }
        layers.copy(id(), next(), 0); clear();
    }
    public static void frameDone() {
        if (!on || !sharing) return;
        int s = next(); layers.copy(id(), s, 1); Layers.finish();
        int p = Shared.SLOT + s * 64; var m = shared.m;
        put(p, at); m.putFloat(p + 24, yaw); m.putFloat(p + 28, pitch); m.putFloat(p + 32, fov); m.putInt(p + 36, inWorld ? outside ? 3 : 1 : 0);
        int a = Shared.AIR + s * 32; m.putInt(a, skyColor); m.putInt(a + 4, fogColor); for (int i = 0; i < 6; i++) m.putFloat(a + 8 + i * 4, fog[i]);
        shared.done(); m.putInt(Shared.SEQ, ++seq);
        clear();                                                       // so the next frame starts see-through, also in menus
    }
    private static int next() { return Math.floorMod(seq + 1, 3); }
    private static int id() { return ((class_10868) class_310.method_1551().method_1522().method_30277()).method_68427(); }
    private static void clear() { class_276 t = class_310.method_1551().method_1522(); RenderSystem.getDevice().createCommandEncoder().clearColorAndDepthTextures(t.method_30277(), 0, t.method_30278(), 1.0); }
}
