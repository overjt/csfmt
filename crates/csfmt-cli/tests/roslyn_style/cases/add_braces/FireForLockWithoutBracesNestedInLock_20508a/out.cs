class Program
{
    static void Main()
    {
        var str1 = "test";
        var str2 = "test";

        lock (str1)
        lock (str2) // VS thinks this should be indented one more level
            {
                return;
            }
    }
}