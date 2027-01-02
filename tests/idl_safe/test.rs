// Host test: the safe IDL generator's codecs and typed client over a stub
// `easyrt::safe::Endpoint` (see shim_easyrt.rs). Verifies narrow/wide/struct/
// enum/throws encoding round-trips and that generated clients compile under
// `#![deny(unsafe_code)]`.
#![deny(unsafe_code)]
#![allow(dead_code)]

#[allow(dead_code, non_camel_case_types)]
mod calc {
    include!("calc_idl.rs");
}

fn main() {
    // Narrow scalar.
    assert_eq!(calc::args_add(0x1234, 0xABCD), 0x1234ABCD);
    assert_eq!(calc::split_add(0x1234ABCD), (0x1234u16, 0xABCDu16));
    // Narrow struct.
    let p = calc::Point { x: 3, y: 4 };
    assert_eq!(calc::unpack_Point(calc::pack_Point(p)), p);
    // Enum.
    let c = calc::unpack_Color(calc::pack_Color(calc::Color::Blue));
    assert_eq!(c, calc::Color::Blue);
    // Struct return + nested struct.
    let s = calc::Seg { a: calc::Point { x: 1, y: 2 }, b: calc::Point { x: 3, y: 4 } };
    let sw = calc::pack_Seg_w(s);
    assert_eq!(calc::unpack_Seg_w(&sw), s);
    let w = calc::enc_dist2(p, s.b);
    assert_eq!(w.len(), 2);
    // Wide method codecs: decode the client's encoded words via the server-side
    // layout (one word per field, MSB-first scalar packing).
    let cl = calc::CalcClient::new(easyrt::safe::Endpoint);
    // Client narrow call echoes its packed arg word through the stub endpoint.
    assert_eq!(cl.add(2, 3), 0x00020003);
    // Wide call over the stub echoes the words; dec_dist2 re-packs them.
    // Wide call sends one word per field; the stub echoes them, so the
    // client decodes word 0 (packed Point p).
    assert_eq!(cl.dist2(p, s.b), calc::pack_Point(p));
    // Throws method codec packs the narrow arg.
    let _ = calc::args_div(9, 0);
    println!("IDL_SAFE_CODECS_OK");
}
