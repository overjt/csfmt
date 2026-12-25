namespace N
{
    class C
    {
        void M()
        {
            WriteLine("""
    a
        b
            c
                d
                    e
    """);
        }

        void WriteLine(string s) { }
        void WriteLine(System.ReadOnlySpan<byte> s) { } 
    }
}