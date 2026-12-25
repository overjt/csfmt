using System.IO;

class C
{
    bool M()
    {
        using (var foo = new MemoryStream())
        {
        }

        return true;
    }
}