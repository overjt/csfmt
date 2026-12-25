using System;
class C
{
    static void Main(object o)
    {
        // Before
        o ??= new C(); // After
    }
}