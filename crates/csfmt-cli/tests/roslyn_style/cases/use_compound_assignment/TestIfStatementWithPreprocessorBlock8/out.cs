using System;
class C
{
    static void Main(object o)
    {
        if (o is null)
#if true
            o = "";
#else
            o = "";
#endif
    }
}