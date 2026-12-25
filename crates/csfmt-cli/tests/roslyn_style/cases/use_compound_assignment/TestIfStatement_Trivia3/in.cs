using System;
class C
{
    static void Main(object o)
    {
        // Before1
        if (o is null)
        {
            // Before2
            o = new C(); // After
        }
    }
}