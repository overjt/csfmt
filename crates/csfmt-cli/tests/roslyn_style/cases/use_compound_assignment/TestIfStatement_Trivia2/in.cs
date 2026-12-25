using System;
class C
{
    static void Main(object o)
    {
        if (o is null)
        {
            // Before
            o = new C(); // After
        }
    }
}