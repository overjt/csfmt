unsafe class Program
{
    private static void Main()
    {
        byte* ptr = null;
        if (ptr is null)
        {
            ptr = Get();
        }
    }

    static byte* Get() => null;
}