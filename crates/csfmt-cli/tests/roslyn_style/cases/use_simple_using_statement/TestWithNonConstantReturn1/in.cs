using System.IO;

class C
{
    bool M(int a, int b)
    {
        using (var foo = new MemoryStream())
        {
        }

        return a > b;
    }
}