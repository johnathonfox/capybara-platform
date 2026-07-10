//! Compile the language-neutral protos in `contracts/proto/` into Rust with
//! prost. Generated modules are `include!`d in `src/lib.rs`.
fn main() {
    let protos = [
        "../../contracts/proto/market.proto",
        "../../contracts/proto/orders.proto",
        "../../contracts/proto/broker.proto",
    ];
    prost_build::compile_protos(&protos, &["../../contracts/proto"])
        .expect("prost-build: compile contracts/proto");
    for p in protos {
        println!("cargo:rerun-if-changed={p}");
    }
}
