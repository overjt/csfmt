using System;
class C
{
    static void Main(object o)
    {
        if (o is null)
        {
            o = "";
        }
        else
        {
            Console.WriteLine();
        }
    }
}