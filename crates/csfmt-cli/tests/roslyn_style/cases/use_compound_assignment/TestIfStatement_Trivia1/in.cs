using System;
class C
{
    static void Main(object o)
    {
        // Before
        if (o is null)
        {
            o = new C();
        } // After
    }
}