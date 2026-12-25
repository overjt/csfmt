using System.IO;

class C
{
    void M()
    {
        using (var foo = new MemoryStream())
        {
        }

        void Inner1() { }
        void Inner2() { }
    }
}