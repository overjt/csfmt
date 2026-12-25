using System;
class C
{
    static void Main(object o)
    {
        if (!object.ReferenceEquals(null, o))
        {
            o = "";
        }
    }
}