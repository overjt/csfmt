using System;

class C
{
    static void Main(object o1, object o2)
    {
        if (o1 is null)
        {
            o2 = "";
        }
    }
}