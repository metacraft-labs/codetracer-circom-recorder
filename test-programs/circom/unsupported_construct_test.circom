pragma circom 2.0.0;

// Circom accepts prefix `~` on a `var`, which the recorder's evaluator
// does not model. Recording this file must fail with an error that
// names the file and the line, rather than writing an empty recording.
template Unsupported() {
    signal input x;
    signal output out;
    var t = ~0;

    out <== x + t;
}

component main = Unsupported();
