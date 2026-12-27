package svc.bridge.mixin;
import java.nio.ByteBuffer; import net.minecraft.*; import org.joml.Vector4f; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfo; import svc.bridge.Bridge;
/** Water, lava, blindness, darkness, weather: SVCraft must not show further than Minecraft does. */
@Mixin(class_758.class) public class FogMixin {
    @Inject(method = "method_71110", at = @At("HEAD")) private void svb$fog(ByteBuffer b, int at, Vector4f color, float a, float c, float d, float e, float f, float g, CallbackInfo ci) { Bridge.fog(color, a, c, d, e, f, g); }
}
