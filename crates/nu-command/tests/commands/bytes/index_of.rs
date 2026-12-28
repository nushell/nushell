use nu_test_support::prelude::*;

#[test]
fn byte_stream_from_file(playground: Playground) -> Result {
    playground.file("sample.bin", [0xffu8, 0x33, 0x44, 0x33, 0x44])?;
    test()
        .cwd(playground.path())
        .run("open --raw sample.bin | bytes index-of --all --end 0x[33 44]")
        .expect_value_eq([3, 1])
}
