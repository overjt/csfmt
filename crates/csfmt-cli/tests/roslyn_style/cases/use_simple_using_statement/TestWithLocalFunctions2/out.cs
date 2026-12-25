using System.IO;

class C
{
    bool M(int a, int b)
    {
        using (var foo = new MemoryStream())
        {
        }

        void Inner1() { }
        void Inner2() { }

        return a > b;
    }
}