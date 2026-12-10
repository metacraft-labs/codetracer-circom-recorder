pragma circom 2.0.0;

// Canonical R1CS XOR gate with explicit bit constraints, instantiated
// once per row of the two-input truth table.
//
// XOR(a, b) = a + b - 2*a*b holds for boolean a and b; the template
// pins a and b to {0, 1} with the usual x * (1 - x) === 0 bit
// constraint and checks that the output is a bit too.  Every
// constraint holds for all four rows, so the witness calculator
// succeeds.
//
// Truth table (one XOR instance per row):
//   x00: a = 0, b = 0  ->  c = 0
//   x01: a = 0, b = 1  ->  c = 1
//   x10: a = 1, b = 0  ->  c = 1
//   x11: a = 1, b = 1  ->  c = 0
//
// The inputs are wired from literals inside the driver rather than
// from `signal input`s on `component main`, so the truth table does
// not depend on an input file.
template XOR() {
    signal input a;
    signal input b;
    signal output c;

    a * (1 - a) === 0;
    b * (1 - b) === 0;
    c <== a + b - 2*a*b;
    c * (1 - c) === 0;
}

template XorTruthTable() {
    signal output c00;
    signal output c01;
    signal output c10;
    signal output c11;

    component x00 = XOR();
    component x01 = XOR();
    component x10 = XOR();
    component x11 = XOR();

    x00.a <== 0;
    x00.b <== 0;
    x01.a <== 0;
    x01.b <== 1;
    x10.a <== 1;
    x10.b <== 0;
    x11.a <== 1;
    x11.b <== 1;

    c00 <== x00.c;
    c01 <== x01.c;
    c10 <== x10.c;
    c11 <== x11.c;
}

component main = XorTruthTable();
