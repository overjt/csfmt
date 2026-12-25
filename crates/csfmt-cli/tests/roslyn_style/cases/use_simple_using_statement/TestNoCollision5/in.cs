using System.IO;

class Program
{
    static void Main()
    {
        using (Stream stream = File.OpenRead("test"))
        {
            Stream stream1;
        }
        using (Stream stream2 = File.OpenRead("test"))
        {
        }
    }
}