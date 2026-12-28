pragma circom 2.0.0;

include "review_comparators.circom";

// Uses IsZero, LessThan and Num2Bits. Inputs are constants so the
// witness calculator and the recorder see the same values without a
// JSON input file.
template ReviewCircuit() {
    signal input dummy;
    signal output iz_zero;
    signal output iz_one;
    signal output lt_yes;
    signal output lt_no;
    signal output bits0;
    signal output bits1;
    signal output bits2;
    signal output bits3;

    component isz0 = IsZero();
    component isz1 = IsZero();
    component lt_a = LessThan(4);
    component lt_b = LessThan(4);
    component n2b = Num2Bits(4);

    isz0.in <== 0;
    isz1.in <== 1;
    iz_zero <== isz0.out;
    iz_one <== isz1.out;

    lt_a.in[0] <== 3;
    lt_a.in[1] <== 7;
    lt_b.in[0] <== 9;
    lt_b.in[1] <== 2;
    lt_yes <== lt_a.out;
    lt_no <== lt_b.out;

    n2b.in <== 5;
    bits0 <== n2b.out[0];
    bits1 <== n2b.out[1];
    bits2 <== n2b.out[2];
    bits3 <== n2b.out[3];
}

component main = ReviewCircuit();
