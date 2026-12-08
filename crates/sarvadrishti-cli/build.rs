// Hybrid-graphics laptops: `NvOptimusEnablement` / `AmdPowerXpressRequestHighPerformance`
// exe se export hon to driver host GL (ANGLE/D3D11) ko discrete GPU par chalata hai.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=sarvadrishti=/EXPORT:NvOptimusEnablement");
        println!("cargo:rustc-link-arg-bin=sarvadrishti=/EXPORT:AmdPowerXpressRequestHighPerformance");
    }
}
