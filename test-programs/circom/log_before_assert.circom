pragma circom 2.0.0;

// log() before a failed assertion must stay in the recording.
// The statement after the assertion must not be recorded as executed.
template LogThenFail() {
    signal input x;
    signal output out;
    signal after;

    out <== x + 1;
    log("before-assert", out);
    out === 2;
    log("after-assert");
    after <== 99;
}

component main = LogThenFail();
