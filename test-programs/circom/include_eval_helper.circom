pragma circom 2.0.0;

include "include_eval_cycle.circom";

function twice(n) {
    return 2 * n;
}

template Doubler() {
    signal input x;
    signal output y;

    y <== twice(x);
}
