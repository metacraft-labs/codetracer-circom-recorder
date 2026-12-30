pragma circom 2.0.0;

// Forms the evaluator must accept:
//   var x[2];  component c;  while  \  array literals  ==>  -->
template Helper() {
    signal input in;
    signal output out;
    out <== in + 1;
}

template ParserNewForms() {
    signal output from_array;
    signal output from_while;
    signal output from_intdiv;
    signal output from_rev;
    signal output from_comp;

    var x[2] = [4, 6];
    var acc = 0;
    var i = 0;
    while (i < 2) {
        acc = acc + x[i];
        i = i + 1;
    }
    from_array <== x[0] + x[1];
    from_while <== acc;
    from_intdiv <== 7 \ 2;

    component c;
    c = Helper();
    10 ==> c.in;
    c.out --> from_rev;
    from_comp <== c.out;
}

component main = ParserNewForms();
