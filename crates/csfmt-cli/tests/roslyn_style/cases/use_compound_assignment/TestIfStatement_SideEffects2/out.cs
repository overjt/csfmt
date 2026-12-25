using System;
class C
{
    static void Main(object o)
    {
        o ??= new C();
    }
}