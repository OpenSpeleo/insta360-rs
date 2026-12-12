pub fn gpu_available_or_skip() -> bool {
    let available = !insta360_rs::gpu::available_adapters().is_empty();
    if !available && std::env::var_os("INSTA360_RS_REQUIRE_GPU").is_some() {
        panic!("INSTA360_RS_REQUIRE_GPU is set but wgpu found no compatible adapter");
    }
    available
}
