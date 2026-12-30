pragma circom 2.0.0;

include "review_bitify.circom";

// IsZero using the usual inverse witness and Boolean constraint.
template IsZero() {
    signal input in;
    signal output out;
    signal inv;

    inv <-- in != 0 ? 1 / in : 0;
    out <== -in * inv + 1;
    in * out === 0;
}

// LessThan via an extra bit of Num2Bits, matching the usual comparator.
template LessThan(n) {
    signal input in[2];
    signal output out;

    component n2b = Num2Bits(n + 1);
    n2b.in <== in[0] + (1 << n) - in[1];
    out <== 1 - n2b.out[n];
}

// Unused on purpose: the reverse assignment `==>` is valid Circom and
// must not abort a recording that never instantiates this template.
template UnusedReverseAssign() {
    signal input in[2];
    signal output out;
    component isz = IsZero();
    in[1] - in[0] ==> isz.in;
    isz.out ==> out;
}
