package svc.bridge.mixin;
import net.minecraft.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.gen.Invoker;
@Mixin(class_757.class) public interface Fov { @Invoker("method_3196") float svb$fov(class_4184 c, float delta, boolean changing); }
