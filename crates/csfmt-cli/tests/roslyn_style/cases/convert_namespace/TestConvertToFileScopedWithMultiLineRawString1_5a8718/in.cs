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
    """u8);
        }

        void WriteLine(string s) { }
        void WriteLine(System.ReadOnlySpan<byte> s) { } 
    }
}