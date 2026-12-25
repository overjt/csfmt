using System;

interface I
{
    void M();
    int P { get; }
    event Action E;

    class Nested
    {
        void M() { }
        int P { get; }
        event Action E;
    }
}