package svc.bridge.mixin;
import com.mojang.blaze3d.pipeline.RenderPipeline; import com.mojang.blaze3d.platform.DepthTestFunction; import org.spongepowered.asm.mixin.*; import org.spongepowered.asm.mixin.injection.*; import org.spongepowered.asm.mixin.injection.callback.CallbackInfoReturnable; import svc.bridge.Bridge;
/** Whatever is hidden by walls in Minecraft must be hidden by SVCraft's walls too, so it has to say how far away it is, also shadows, glowing eyes and other see-through parts. */
@Mixin(value = RenderPipeline.class, remap = false) public class PipelineMixin {
    @Shadow @Final private DepthTestFunction depthTestFunction;
    @Shadow @Final private net.minecraft.class_2960 location;
    @Inject(method = "isWriteDepth", at = @At("RETURN"), cancellable = true) private void svb$depth(CallbackInfoReturnable<Boolean> r) { if (Bridge.drawing() && depthTestFunction != DepthTestFunction.NO_DEPTH_TEST) r.setReturnValue(true); }
    @Inject(method = "isWriteAlpha", at = @At("RETURN"), cancellable = true) private void svb$alpha(CallbackInfoReturnable<Boolean> r) { if (Bridge.drawing()) r.setReturnValue(true); else if (Bridge.keepsAlpha(location)) r.setReturnValue(false); }
}
