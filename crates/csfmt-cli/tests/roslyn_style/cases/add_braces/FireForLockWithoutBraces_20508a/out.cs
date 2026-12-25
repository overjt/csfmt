class Program
{
    static void Main()
    {
        var str = "test";
        lock (str)
        {
            return;
        }
    }
}