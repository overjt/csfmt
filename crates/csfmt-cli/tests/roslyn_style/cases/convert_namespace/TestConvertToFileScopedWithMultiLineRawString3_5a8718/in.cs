namespace N
{
    class C
    {
        void M()
        {
            System.Console.WriteLine("""
a // error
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