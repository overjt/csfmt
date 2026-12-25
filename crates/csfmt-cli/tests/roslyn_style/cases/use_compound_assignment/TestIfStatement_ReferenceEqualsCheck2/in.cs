using System;
class C
{
    static void Main(object o)
    {
        if (ReferenceEquals(null, o))
        {
            o = "";
        }
    }
}