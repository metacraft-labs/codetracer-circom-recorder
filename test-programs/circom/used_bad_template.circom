pragma circom 2.0.0;

include "unused_bad_template.circom";

template Main() {
    signal input x;
    signal output y;
    component u = UnusedBad();
    u.x <== 4;
    y <== u.out;
}

component main = Main();
