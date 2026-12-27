package svc.bridge.mixin;
import net.minecraft.*; import org.spongepowered.asm.mixin.Mixin; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfo; import svc.bridge.Bridge;
@Mixin(class_9975.class) public class SkyMixin {
    @Inject(method = "method_74926", at = @At("RETURN")) private void svb$sky(class_638 w, float delta, class_4184 c, class_12076 s, CallbackInfo ci) { Bridge.sky(s.field_63097); }
}
