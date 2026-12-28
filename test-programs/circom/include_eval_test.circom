pragma circom 2.0.0;

include "include_eval_helper.circom";

// Included templates and functions must be evaluated, with steps in
// the file that declares them. `include_eval_helper.circom` also
// includes `include_eval_cycle.circom`, which includes the helper
// again (a cycle).
//
// Computation with the recorder's default input x = 0:
//   inner.x = 3
//   inner.y = twice(3) = 6
//   y = 6
template Driver() {
    signal input x;
    signal output y;

    component inner = Doubler();
    inner.x <== 3;
    y <== inner.y;
}

component main = Driver();
