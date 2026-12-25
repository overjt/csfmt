using System;

internal interface I
{
    public void M();
    public int P { get; }
    public event Action E;

    public class Nested
    {
        private void M() { }
        private int P { get; }
        private event Action E;
    }
}