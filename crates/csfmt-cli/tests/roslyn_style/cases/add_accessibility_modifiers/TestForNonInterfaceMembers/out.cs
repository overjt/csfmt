using System;

internal interface I
{
    void M();
    int P { get; }
    event Action E;

    class Nested
    {
        private void M() { }
        private int P { get; }
        private event Action E;
    }
}