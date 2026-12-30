pragma circom 2.0.0;

// `~` is valid Circom and is still outside the evaluator. The unused
// template must not abort a recording of Main.
template UnusedBad() {
    signal input x;
    signal output out;
    var t = ~0;
    out <== x + t;
}

template UsedOk() {
    signal input x;
    signal output y;
    y <== x + 1;
}
