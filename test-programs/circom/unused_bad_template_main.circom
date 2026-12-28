pragma circom 2.0.0;

include "unused_bad_template.circom";

template Main() {
    signal input x;
    signal output y;
    component u = UsedOk();
    u.x <== 4;
    y <== u.y;
}

component main = Main();
