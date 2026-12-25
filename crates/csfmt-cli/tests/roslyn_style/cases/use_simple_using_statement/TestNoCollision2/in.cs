using System.IO;

class Program
{
    static void Main()
    {
        using (Stream stream = File.OpenRead("test"))
        {
        }
        using (Stream stream1 = File.OpenRead("test"))
        {
            Stream stream2;
        }
    }
}