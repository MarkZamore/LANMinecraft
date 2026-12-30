fn main() {
    // The differential suite has its own disposable workspace and network
    // fixtures. Plain workspace tests must not depend on installed user packs.
    println!("cargo:rerun-if-env-changed=LM_PACK_QA_ROOT");
    println!("cargo:rerun-if-env-changed=LM_PACK_AI_SOURCE");
    println!("cargo:rerun-if-env-changed=LM_PACK_MATRIX");
    println!("cargo:rustc-check-cfg=cfg(matrix_qa)");
    if std::env::var_os("LM_PACK_MATRIX").is_some() {
        println!("cargo:rustc-cfg=matrix_qa");
    }
    println!("cargo:rustc-check-cfg=cfg(ai_cache_qa)");
    if std::env::var_os("LM_PACK_AI_SOURCE").is_some() {
        println!("cargo:rustc-cfg=ai_cache_qa");
    }
    println!("cargo:rustc-check-cfg=cfg(reference_qa)");
    if std::env::var_os("LM_PACK_QA_ROOT").is_some() {
        println!("cargo:rustc-cfg=reference_qa");
    }
}
