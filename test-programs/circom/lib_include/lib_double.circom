pragma circom 2.0.0;

template LibDouble() {
    signal input x;
    signal output y;

    y <== 2 * x;
}
