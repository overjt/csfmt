unsafe class Program
{
    private static void Main()
    {
        byte* ptr = null;
        ptr ??= Get();
    }

    static byte* Get() => null;
}