package svc.bridge;

import java.io.*;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.util.*;
import net.fabricmc.fabric.api.client.keybinding.v1.KeyBindingHelper;
import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.*;
import org.lwjgl.glfw.GLFW;

/** The key that starts and stops SVCraft. Unpacks the program from this mod, checks it, and starts it with the player's own game files. */
final class Start {
    static final String COFFEE = "https://buymeacoffee.com/MRuprecht", PAGE = "/svcraft/";
    private static class_304 key; private static Process running; private static Path log; private static long began; private static boolean asked, thanked, busy, stopped;

    static Path folder() { return FabricLoader.getInstance().getGameDir().resolve("svcraft"); }
    private static String version() { return FabricLoader.getInstance().getModContainer("svcraft").get().getMetadata().getVersion().getFriendlyString(); }
    private static boolean mod(String id) { return FabricLoader.getInstance().isModLoaded(id); }

    static void register() {
        key = KeyBindingHelper.registerKeyBinding(new class_304("key.svcraft.start", GLFW.GLFW_KEY_F8, class_304.class_11900.method_74698(class_2960.method_60655("svcraft", "main"))));
    }
    /** Why this computer cannot run SVCraft at all, or null. */
    static String unsupported() {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT), cpu = System.getProperty("os.arch", "");
        if (!os.contains("windows") || !(cpu.equals("amd64") || cpu.equals("x86_64"))) return "SVCraft only works on 64-bit Windows so far. Minecraft keeps drawing the world itself.";
        return null;
    }
    private static String trouble() {
        String u = unsupported(); if (u != null) return u;
        if (Bridge.shared == null) return "SVCraft could not make its folder. Details are in Minecraft's log.";
        if (Data.states() != Data.STATES) return "SVCraft cannot draw blocks added by mods yet, and one of your mods adds some. Minecraft keeps drawing the world itself.";
        if (mod("iris") && shaders()) return "Turn shaders off to use SVCraft.";
        return null;
    }
    private static boolean shaders() {
        try { Class<?> c = Class.forName("net.irisshaders.iris.api.v0.IrisApi"); Object o = c.getMethod("getInstance").invoke(null); return (Boolean) c.getMethod("isShaderPackInUse").invoke(o); }
        catch (Throwable t) { return false; }
    }
    static void tick(class_310 mc) {
        boolean pressed = false; while (key.method_1436()) pressed = true;
        if (Boolean.getBoolean("svcraft.auto") && !asked && mc.field_1724 != null && mc.field_1724.field_6012 > 60) pressed = asked = true;
        if (pressed && !busy) { if (running != null && running.isAlive()) { stopped = true; running.destroy(); } else start(mc); }
        if (running != null && !running.isAlive()) {
            int code = running.exitValue(); boolean quick = System.nanoTime() - began < 20_000_000_000L; running = null;
            if (stopped || code == 0 || !quick) thanks(mc); else say(mc, "SVCraft could not start: " + why() + " Minecraft keeps drawing the world itself.");
        }
    }
    private static void start(class_310 mc) {
        String no = trouble(); if (no != null) { say(mc, no); return; }
        busy = true;
        try {
            Path dir = folder(), data = dir.resolve("data-1.21.11"), exe = unpack(dir);
            Data.write(data);
            Path grass = FabricLoader.getInstance().getConfigDir().resolve("bettergrass.json"), copy = data.resolve("config").resolve("bettergrass.json");
            Files.createDirectories(copy.getParent());
            if (mod("bettergrass") && Files.exists(grass)) Files.copy(grass, copy, StandardCopyOption.REPLACE_EXISTING); else Files.deleteIfExists(copy);
            class_1041 w = mc.method_22683(); boolean full = w.method_4498();
            List<String> c = new ArrayList<>(List.of(exe.toString(), "--bridge", "--data", data.toString(), "--jar", game().toString(), "--size", w.method_4489() + "x" + w.method_4506()));
            if (full) { w.method_4500(); c.add("--borderless"); }                     // a hidden fullscreen window would stop drawing
            if (mod("betterblockentities")) c.add("--shapes");
            for (class_3288 p : mc.method_1520().method_14444()) {                    // lowest first, as the program wants it
                String id = p.method_14463(); if (!id.startsWith("file/")) continue;
                Path f = FabricLoader.getInstance().getGameDir().resolve("resourcepacks").resolve(id.substring(5));
                if (Files.exists(f)) { c.add("--pack"); c.add(f.toString()); }
            }
            log = dir.resolve("log.txt");
            running = new ProcessBuilder(c).directory(dir.toFile()).redirectErrorStream(true).redirectOutput(log.toFile()).start();
            running.getOutputStream().close(); began = System.nanoTime(); thanked = stopped = false;
            say(mc, "Starting SVCraft. Close its window or press the key again to go back to Minecraft's own drawing.");
        } catch (Exception e) { e.printStackTrace(); say(mc, "SVCraft could not start: " + e.getMessage()); }
        busy = false;
    }
    private static Path game() {
        for (Path p : FabricLoader.getInstance().getModContainer("minecraft").get().getOrigin().getPaths()) if (Files.isRegularFile(p)) try (java.util.zip.ZipFile z = new java.util.zip.ZipFile(p.toFile())) {
            if (z.getEntry("assets/minecraft/blockstates/stone.json") != null) return p;
        } catch (IOException e) { }
        throw new IllegalStateException("Minecraft's own jar was not found.");
    }
    /** Every version gets its own folder. The program only runs if it is exactly the one this mod was built with. */
    private static Path unpack(Path dir) throws Exception {
        String want; try (InputStream i = Start.class.getResourceAsStream(PAGE + "svcraft.exe.sha256")) { if (i == null) throw new IOException("this copy of the mod has no program in it."); want = new String(i.readAllBytes(), StandardCharsets.US_ASCII).trim(); }
        Path exe = dir.resolve(version()).resolve("svcraft.exe");
        if (Files.exists(exe) && hash(Files.readAllBytes(exe)).equals(want)) return exe;
        byte[] b; try (InputStream i = Start.class.getResourceAsStream(PAGE + "svcraft.exe")) { if (i == null) throw new IOException("this copy of the mod has no program in it."); b = i.readAllBytes(); }
        if (!hash(b).equals(want)) throw new IOException("the program in the mod is damaged. Download the mod again.");
        Files.createDirectories(exe.getParent()); Files.write(exe, b);
        if (!Files.exists(exe) || !hash(Files.readAllBytes(exe)).equals(want)) throw new IOException("the program was changed or removed right after unpacking, maybe by an antivirus.");
        return exe;
    }
    private static String hash(byte[] b) throws Exception { return HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(b)); }
    private static String why() {
        try { List<String> l = Files.readAllLines(log); for (int i = l.size() - 1; i >= 0; i--) if (!l.get(i).isBlank()) { String s = l.get(i).replaceFirst("^SVCraft: ", "").strip(); return s.endsWith(".") ? s : s + "."; } } catch (IOException e) { }
        return "no reason given.";
    }
    /** Once per game start, after playing with it. */
    private static void thanks(class_310 mc) {
        if (thanked || System.getProperty("svcraft.thanked") != null) return;
        thanked = true; System.setProperty("svcraft.thanked", "1");
        mc.field_1705.method_1743().method_1812(class_2561.method_43470("[SVCraft] Back to Minecraft's own drawing. SVCraft is free; if you like it, you can ")
            .method_10852(class_2561.method_43470("buy me a coffee").method_27694(s -> s.method_30938(true).method_10958(new class_2558.class_10608(URI.create(COFFEE))))).method_27693("."));
    }
    private static void say(class_310 mc, String s) { System.out.println("[svcraft] " + s); mc.field_1705.method_1743().method_1812(class_2561.method_43470("[SVCraft] " + s)); }
}
