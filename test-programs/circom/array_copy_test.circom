pragma circom 2.0.0;

// Whole-array assignment: `b` must receive both elements of `a`.
template ArrayCopy() {
    signal a[2];
    signal output b[2];
    signal output b0;
    signal output b1;

    a[0] <== 3;
    a[1] <== 5;
    b <== a;
    b0 <== b[0];
    b1 <== b[1];
}

component main = ArrayCopy();
