using System;
class C
{
    static void Main(object o)
    {
        if (o is null)
        {
#if true
            o = "";
#elif X
            Console.WriteLine("Only run if o is null");
#endif
        }
    }
}