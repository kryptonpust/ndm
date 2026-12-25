//! Writes the Kotlin bindings from the built library (see `apps/android/README.md`).
fn main() {
    uniffi::uniffi_bindgen_main();
}
