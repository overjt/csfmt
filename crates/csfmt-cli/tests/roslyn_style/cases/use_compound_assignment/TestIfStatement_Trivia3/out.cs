using System;
class C
{
    static void Main(object o)
    {
        // Before1
        // Before2
        o ??= new C(); // After
    }
}