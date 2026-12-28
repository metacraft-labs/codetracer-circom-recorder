pragma circom 2.0.0;

// Num2Bits-style decomposition used by the comparator circuit.
// Same shape as the usual bitify helper: N output bits, a running
// linear combination, and a Boolean constraint on each bit.
template Num2Bits(N) {
    signal input in;
    signal output out[N];

    var lc1 = 0;
    var e2 = 1;
    for (var i = 0; i < N; i++) {
        out[i] <-- (in >> i) & 1;
        out[i] * (out[i] - 1) === 0;
        lc1 = lc1 + out[i] * e2;
        e2 = e2 + e2;
    }
    lc1 === in;
}
