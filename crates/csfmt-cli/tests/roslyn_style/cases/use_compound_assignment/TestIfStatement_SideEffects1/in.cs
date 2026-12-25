using System;

class C
{
    private object o;

    static void Main()
    {
        if (new C().o is null)
        {
            new C().o = "";
        }
    }
}