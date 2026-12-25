using System;
class C
{
    static void Main(object o)
    {
        if (o is null)
        {
#if X
            Console.WriteLine("Only run if o is null");
#elif true
            o = "";
#endif
        }
    }
}