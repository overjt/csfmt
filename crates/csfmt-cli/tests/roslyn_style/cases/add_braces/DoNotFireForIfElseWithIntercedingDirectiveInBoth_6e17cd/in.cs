#define test
class Program
{
    static void Main()
    {
        if (true)
#if test
            return;
        else
#endif
            return;
    }
}