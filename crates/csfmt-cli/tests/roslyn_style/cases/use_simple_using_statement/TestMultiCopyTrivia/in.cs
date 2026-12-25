class Program
{
    static void Main(string[] args)
    {
        using (var x = y)
        using (var a = b)
        {
            // comment
        }
    }
}