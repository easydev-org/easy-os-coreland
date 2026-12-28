// Host-side shim for the `easyrt::safe` surface used by IDL-generated clients
// (no syscalls / no_std). Records the last call for the codec round-trip test.
pub mod safe {
    #[derive(Clone, Copy)]
    pub struct Message {
        pub len: usize,
        pub words: [u64; 16],
    }
    impl Message {
        pub fn word(&self, i: usize) -> u64 { if i < self.len { self.words[i] } else { 0 } }
    }
    pub struct Endpoint;
    impl Endpoint {
        pub fn call(&self, _label: u64, words: &[u64]) -> Message {
            // Echo the argument words back as the reply (wide) and mirror
            // word 0 (narrow); the test verifies the client codecs round-trip.
            let mut m = Message { len: words.len().min(16), words: [0; 16] };
            for i in 0..m.len { m.words[i] = words[i]; }
            if m.len == 0 { m.len = 1; }
            m
        }
    }
}
