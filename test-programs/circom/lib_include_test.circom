pragma circom 2.0.0;

include "lib_double.circom";

// Resolved through a `-l` library folder: `lib_double.circom` is not
// next to this file.
template Driver() {
    signal input x;
    signal output y;

    component inner = LibDouble();
    inner.x <== 4;
    y <== inner.y;
}

component main = Driver();
