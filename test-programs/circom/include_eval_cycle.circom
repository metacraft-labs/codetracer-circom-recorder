pragma circom 2.0.0;

// Cycle partner of include_eval_helper.circom: each file includes the
// other. Circom loads each file once; the recorder must do the same.
include "include_eval_helper.circom";

template CycleNoop() {
    signal output z;
    z <== 0;
}
